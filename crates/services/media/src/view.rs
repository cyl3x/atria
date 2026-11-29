//! What the `Media` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`MediaState`] onto them, and its actions.

use std::borrow::Cow;
use std::time::Duration;

use atria_core::definition::{Action, Context, Project, Query, Shape, Value, View};
use atria_core::{Cached, Image, ImageCache};

use crate::state::{Capabilities, LoopStatus, PlaybackStatus, Player, Track};
use crate::{MediaState, PlayerName};

/// The track a player is on. A field the player doesn't send is empty.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "MediaTrack")]
pub struct MediaTrackRow {
    /// What `Media.set-position` takes to know the track; empty without a track, an object path
    /// never being empty.
    pub id: String,
    /// The track's title.
    pub title: String,
    /// The track's artists.
    pub artists: Vec<String>,
    /// The track's album.
    pub album: String,
    /// How long it is; meaningful while `has-length` (a stream has none).
    #[shape(has_doc = "Whether `length` is known: it is meaningful only while this is true.")]
    pub length: Option<Duration>,
    /// Its album art, as the player sends it: usually `file://` or `https://`; empty for a file
    /// of a player that is sandboxed or can't be checked.
    pub art_url: String,
    /// Its album art, loaded from the file a `file://` `art-url` names; empty while it loads, for
    /// another scheme, for a player that is sandboxed or can't be checked, and when the file isn't
    /// a picture the shell reads.
    pub art: Image,
    /// Where the media is.
    pub url: String,
}

/// A media player, such as a music player or a browser tab playing a video.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "MediaPlayer")]
pub struct MediaPlayerRow {
    /// Its bus name, such as `org.mpris.MediaPlayer2.spotify`, which the actions take; stable
    /// while the player is on the bus.
    pub id: String,
    /// The application, such as `firefox`: the same for every instance of it, and a fallback for
    /// its icon when `desktop-entry` is empty.
    pub app: String,
    /// What to call it, such as `Mozilla Firefox`; empty when it doesn't say.
    pub identity: String,
    /// Its desktop entry, such as `firefox`: the key to its icon. Empty when it doesn't say.
    pub desktop_entry: String,
    /// Whether it plays, is paused or is stopped.
    pub status: PlaybackStatus,
    /// How it repeats; meaningful while `has-loop-status` (it supports repeating).
    #[shape(has_doc = "Whether `loop-status` is known: it is meaningful only while this is true.")]
    pub loop_status: Option<LoopStatus>,
    /// Whether it plays in random order; meaningful while `has-shuffle` (it supports that).
    #[shape(has_doc = "Whether `shuffle` is known: it is meaningful only while this is true.")]
    pub shuffle: Option<bool>,
    /// Its own volume, 0 silent and 1 full; meaningful while `has-volume`.
    #[shape(has_doc = "Whether `volume` is known: it is meaningful only while this is true.")]
    pub volume: Option<f64>,
    /// How fast it plays, 1 at normal speed.
    pub rate: f64,
    /// What it can be told to do.
    pub can: Capabilities,
    /// The track it is on.
    pub track: MediaTrackRow,
    /// Whether it reports where in the track it is: `Media.position-of(id)` has an answer. It
    /// doesn't while the player plays no track or doesn't say.
    pub reports_position: bool,
}

/// Media players, from the media service on MPRIS: every player on the session bus, its track, and
/// its controls.
///
/// The service follows the players while a counting window reads `players`, `active` or
/// `position`, and not otherwise.
///
/// The position without a timer in the config: players don't announce their position as it moves,
/// so the service computes where the active player is from where it last read it, and `position`
/// is that, as of the last state: it moves once per `position-every(interval)` (a second when a
/// window reads it and asks nothing) while some player plays, and stands still otherwise:
///
/// ```slint
/// Text { text: round(Media.position / 1s) + " s"; }
/// ```
///
/// A bar shows `Media.active` while `Media.has-active`: the player that started playing last,
/// else the paused one that played last. Stopped players and playerctld's mirror don't count; the
/// others are in `players`. At most 32 players are followed, and 4 per connection.
///
/// Album art is `track.art`, loaded off the UI thread from the local file `track.art-url` names;
/// remote covers (`https://`) aren't loaded.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Media",
    availability,
    context = MediaImages,
    available_doc = "Whether the service reaches the session bus; `players` is empty while it doesn't."
)]
pub struct MediaView {
    /// Every player except playerctld's mirror, the active one first: the one that started
    /// playing last, then those that played before, the one that stopped last first, then those
    /// never seen playing in the order they appeared. Rows are keyed by `id`.
    #[view(key = id, watched)]
    pub players: Vec<MediaPlayerRow>,
    /// The first of `players`: the one a bar shows, the one playing that started last, else the
    /// paused one that played last; none when nothing plays or is paused. Meaningful while
    /// `has-active`.
    #[view(
        watched,
        has_doc = "Whether `active` is known: it is meaningful only while this is true."
    )]
    pub active: Option<MediaPlayerRow>,
    /// Where in its track the active player is, 0 without one or without a position it reports;
    /// at most the track's length.
    #[view(rate = "1s")]
    pub position: Duration,
}

/// What the view of `Media` shares on the UI thread: the pictures of the players' art, made once
/// while the same pixels come.
#[derive(Debug)]
pub struct MediaImages {
    art: ImageCache<String>,
}

impl Default for MediaImages {
    fn default() -> Self {
        Self {
            art: ImageCache::new("media art"),
        }
    }
}

impl Context for MediaImages {
    fn caches(&self, each: &mut dyn FnMut(&dyn Cached)) {
        each(&self.art);
    }
}

impl Project<MediaState> for MediaView {
    fn project(state: &MediaState, images: &MediaImages) -> Self {
        Self {
            players: state
                .players
                .iter()
                .map(|player| row(player, images))
                .collect(),
            active: state.active().map(|player| row(player, images)),
            position: state.position,
        }
    }
}

fn row(player: &Player, images: &MediaImages) -> MediaPlayerRow {
    MediaPlayerRow {
        id: player.name.0.clone(),
        app: player.app.clone(),
        identity: player.identity.clone(),
        desktop_entry: player.desktop_entry.clone(),
        status: player.status,
        loop_status: player.loop_status,
        shuffle: player.shuffle,
        volume: player.volume,
        rate: player.rate,
        can: player.can,
        track: track(player, images),
        reports_position: player.position.is_some(),
    }
}

fn track(player: &Player, images: &MediaImages) -> MediaTrackRow {
    let Track {
        id,
        title,
        artists,
        album,
        length,
        art_url,
        url,
        ..
    } = &player.track;
    MediaTrackRow {
        id: id.as_ref().map(|id| id.0.clone()).unwrap_or_default(),
        title: title.clone(),
        artists: artists.clone(),
        album: album.clone(),
        length: *length,
        art_url: art_url.clone(),
        art: Image(
            player
                .art
                .as_ref()
                .map(|pixels| images.art.picture(player.name.0.clone(), pixels)),
        ),
        url: url.clone(),
    }
}

/// Where in its track the player `player-id` names is now, the `id` of a `Media.players` row: its
/// position as read, moved on at its rate while it plays, at most the track's length. 0 for a
/// player that is stopped or the service doesn't know. The service answers at every whole second
/// of the wall clock while a binding asks, and not at all otherwise; `Media.position` is the active
/// player's.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Duration)]
pub struct PositionOf {
    /// The player's `id`.
    pub player_id: String,
}

/// A distance in the track, forward when positive and backward when negative: a Slint `duration`
/// in milliseconds that may be below zero, which [`Duration`] can't be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekOffset(pub f64);

impl Shape for SeekOffset {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("duration")
    }

    fn to_value(&self) -> Value {
        Value::Number(self.0)
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_number().map(Self)
    }
}

/// Sets whether the player plays, is paused or is stopped: it plays, pauses or stops to reach
/// `status`, and does nothing when it is there. A player that can't reach the status, as one that
/// can't pause, is left as it is and a `warn` line says so.
#[derive(Debug, Action)]
#[action(setter, target = player_id)]
pub struct SetStatus {
    /// The player's `id`.
    pub player_id: String,
    /// What it should do.
    pub status: PlaybackStatus,
}

/// Skips to the next track.
#[derive(Debug, Action)]
#[action(command)]
pub struct Next {
    /// The player's `id`.
    pub player_id: String,
}

/// Goes back to the previous track.
#[derive(Debug, Action)]
#[action(command)]
pub struct Previous {
    /// The player's `id`.
    pub player_id: String,
}

/// Jumps to a position in the track with this id (`track.id`); ignored once the player has moved
/// on to another track.
#[derive(Debug, Action)]
#[action(setter, target = player_id)]
pub struct SetPosition {
    /// The player's `id`.
    pub player_id: String,
    /// The track's `id`, empty for none.
    pub track_id: String,
    /// Where in the track.
    pub position: Duration,
}

/// Jumps forward by a positive offset, back by a negative one.
#[derive(Debug, Action)]
#[action(command)]
pub struct Seek {
    /// The player's `id`.
    pub player_id: String,
    /// How far.
    pub offset: SeekOffset,
}

/// Sets the player's own volume, 0 silent and 1 full.
#[derive(Debug, Action)]
#[action(setter, target = player_id)]
pub struct SetVolume {
    /// The player's `id`.
    pub player_id: String,
    /// The volume.
    pub volume: f64,
}

/// Sets how the player repeats.
#[derive(Debug, Action)]
#[action(setter, target = player_id)]
pub struct SetLoopStatus {
    /// The player's `id`.
    pub player_id: String,
    /// How it repeats.
    pub loop_status: LoopStatus,
}

/// Turns shuffle on or off.
#[derive(Debug, Action)]
#[action(setter, target = player_id)]
pub struct SetShuffle {
    /// The player's `id`.
    pub player_id: String,
    /// Whether it shuffles.
    pub shuffle: bool,
}

/// Brings the player's window to the front.
#[derive(Debug, Action)]
#[action(command)]
pub struct Raise {
    /// The player's `id`.
    pub player_id: String,
}

/// What the actions' calls are ordered by: the calls to one aspect of one player run in order,
/// and a newer one replaces one that waits, so a player that doesn't answer isn't flooded while
/// another aspect still goes through.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Lane {
    /// An aspect of a player.
    Player(PlayerName, Facet),
}

/// What of a player an action acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Facet {
    /// Whether it plays, and which track: set playback, next and previous.
    Transport,
    /// Where in the track it is: set position and seek.
    Position,
    /// Its volume.
    Volume,
    /// How it repeats.
    Loop,
    /// Whether it shuffles.
    Shuffle,
    /// Its window.
    Raise,
}

#[cfg(test)]
mod tests {
    use atria_core::Pixels;
    use atria_core::definition::{Callback, Service as _, check_generated};
    use atria_test_support::Properties;

    use super::*;
    use crate::Media;
    use crate::state::{Position, Timestamp, TrackId};

    fn playing(read_at: Timestamp) -> Player {
        Player {
            name: PlayerName("org.mpris.MediaPlayer2.mpv".into()),
            app: "mpv".into(),
            identity: "mpv Media Player".into(),
            desktop_entry: "mpv".into(),
            status: PlaybackStatus::Playing,
            loop_status: Some(LoopStatus::Playlist),
            shuffle: Some(true),
            volume: Some(0.5),
            rate: 1.0,
            can: Capabilities {
                control: true,
                play: true,
                pause: true,
                next: true,
                previous: false,
                seek: true,
                raise: false,
            },
            track: Track {
                id: Some(TrackId("/org/mpv/Track/1".into())),
                title: "Title".into(),
                artists: vec!["One".into(), "Two".into()],
                album: "Album".into(),
                length: Some(Duration::from_mins(3)),
                art_url: "file:///tmp/cover.jpg".into(),
                art_file: "/tmp/cover.jpg".into(),
                url: "file:///tmp/song.ogg".into(),
            },
            position: Some(Position {
                elapsed: Duration::from_secs(10),
                read_at,
            }),
            art: None,
        }
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Media::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_player_shows_with_its_options_flattened() {
        let view = MediaView::project(
            &MediaState {
                players: vec![playing(Timestamp::default()), Player::default()],
                ..MediaState::default()
            },
            &MediaImages::default(),
        );
        let first = &view.players[0];
        assert_eq!(first.id, "org.mpris.MediaPlayer2.mpv");
        assert_eq!(first.loop_status, Some(LoopStatus::Playlist));
        assert_eq!(first.track.id, "/org/mpv/Track/1");
        assert_eq!(first.track.length, Some(Duration::from_mins(3)));
        assert!(first.reports_position);
        let bare = &view.players[1];
        assert_eq!(bare.track.id, "");
        assert!(!bare.reports_position);
        let value = bare.to_value();
        assert_eq!(value.field("reports-position"), Some(&Value::Bool(false)));
        assert_eq!(
            value.field("loop-status"),
            Some(&Value::variant("MediaLoopStatus", "off"))
        );
    }

    #[test]
    fn the_active_player_is_the_first_playing_else_the_first_paused() {
        let named = |name: &str, status| Player {
            name: PlayerName(name.into()),
            status,
            ..Player::default()
        };
        let images = MediaImages::default();
        let active = |players: Vec<Player>| {
            MediaView::project(
                &MediaState {
                    players,
                    position: Duration::from_secs(7),
                },
                &images,
            )
        };
        let shown = active(vec![
            named("stopped", PlaybackStatus::Stopped),
            named("paused", PlaybackStatus::Paused),
            named("playing", PlaybackStatus::Playing),
            named("playing-earlier", PlaybackStatus::Playing),
        ]);
        assert_eq!(shown.active.map(|row| row.id), Some("playing".into()));
        assert_eq!(shown.position, Duration::from_secs(7));
        let shown = active(vec![
            named("stopped", PlaybackStatus::Stopped),
            named("paused", PlaybackStatus::Paused),
        ]);
        assert_eq!(shown.active.map(|row| row.id), Some("paused".into()));
        let shown = active(vec![named("stopped", PlaybackStatus::Stopped)]);
        assert_eq!(shown.active, None);
        assert_eq!(active(vec![]).active, None);
    }

    #[test]
    fn art_is_one_picture_for_a_player_while_the_same_pixels_come() {
        let images = MediaImages::default();
        let pixels = Pixels::new(1, 1, &[9; 4]).unwrap();
        let mut player = playing(Timestamp::default());
        player.art = Some(pixels.clone());
        let state = MediaState {
            players: vec![player],
            ..MediaState::default()
        };
        let view = MediaView::project(&state, &images);
        let again = MediaView::project(&state, &images);
        let picture = view.players[0].track.art.0.clone();
        assert!(picture.is_some());
        assert_eq!(picture, again.players[0].track.art.0);
        assert_eq!(
            picture,
            view.active.unwrap().track.art.0,
            "shared by the active row"
        );
        let bare = MediaView::project(
            &MediaState {
                players: vec![playing(Timestamp::default())],
                ..MediaState::default()
            },
            &images,
        );
        assert_eq!(bare.players[0].track.art, Image(None));
    }

    #[test]
    fn the_actions_are_callbacks_named_by_their_types() {
        let definition = Media::definition();
        let names: Vec<&str> = definition.globals[0]
            .actions
            .iter()
            .map(|action| action.name)
            .collect();
        for name in [
            "set-status",
            "next",
            "previous",
            "set-position",
            "seek",
            "set-volume",
            "set-loop-status",
            "set-shuffle",
            "raise",
        ] {
            assert!(names.contains(&name), "{name} is not among {names:?}");
        }
        let parsed = SetStatus::parse(
            &[
                Value::from("org.mpris.MediaPlayer2.mpv"),
                Value::variant("MediaPlaybackStatus", "paused"),
            ],
            None,
        );
        let parsed = parsed.ok();
        assert_eq!(
            parsed.as_ref().map(|action| action.player_id.as_str()),
            Some("org.mpris.MediaPlayer2.mpv")
        );
        assert_eq!(
            parsed.map(|action| action.status),
            Some(PlaybackStatus::Paused)
        );
    }

    #[test]
    fn the_position_is_read_by_the_second_and_the_players_written_with_the_state() {
        let state = MediaState {
            players: vec![playing(Timestamp::default())],
            position: Duration::from_secs(42),
        };
        let definition = Media::definition();
        let written = Properties::of(&definition.globals[0], Some(&state));
        assert_eq!(written.get("position"), Some(&Value::Number(42_000.0)));
        assert_eq!(written.get("has-active"), Some(&Value::Bool(true)));
    }

    #[test]
    fn a_seek_offset_may_be_negative() {
        assert_eq!(
            SeekOffset::from_value(&Value::Number(-5.0)),
            Some(SeekOffset(-5.0))
        );
        assert_eq!(SeekOffset::from_value(&Value::from("x")), None);
    }
}
