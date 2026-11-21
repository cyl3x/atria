//! The media service's state: plain data the rest of the shell reads, and where a playing track is
//! now. Reading it from the bus is the props module's.

use std::fmt;
use std::time::Duration;

use atria_core::Pixels;
use atria_core::definition::Shape;
use rustix::time::{ClockId, clock_gettime};

/// Every MPRIS player on the session bus.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaState {
    /// The players, the active one first: those playing, the one that started last first; then
    /// those that played before, the one that stopped last first; then those never seen playing,
    /// in the order they appeared. A player is listed once its properties have been read.
    pub players: Vec<Player>,
    /// Where in its track the active player is, as of the last state: its position computed at
    /// the moment the state was made; zero without an active player or a position.
    pub position: Duration,
}

impl MediaState {
    /// The active player, the one a bar shows: the playing player that started last; else the
    /// paused one that was last playing, or one first seen paused and never playing, in the
    /// order they appeared. `None` when no player plays or is paused: a stopped player doesn't
    /// count. Playerctld's mirror is never listed, so never active.
    ///
    /// The service keeps when each player last started or stopped playing, which orders
    /// [`players`](Self::players); a start and a stop of playback is a change of its status
    /// between playing and not.
    pub fn active(&self) -> Option<&Player> {
        let with = |status| self.players.iter().find(|player| player.status == status);
        with(PlaybackStatus::Playing).or_else(|| with(PlaybackStatus::Paused))
    }
}

/// A player's bus name, such as `org.mpris.MediaPlayer2.spotify`, or
/// `org.mpris.MediaPlayer2.firefox.instance_1_23` for one of several instances. Commands name the
/// player by it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlayerName(pub String);

impl fmt::Display for PlayerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A track's `mpris:trackid`: an object path as the specification says, or whatever text the
/// player sends instead (Spotify has sent `spotify:track:…`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackId(pub String);

/// One MPRIS player. A property the player doesn't have, or sends with the wrong type, takes its
/// default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Player {
    /// Its bus name.
    pub name: PlayerName,
    /// The bus name without `org.mpris.MediaPlayer2.` and an instance suffix (`.instance…`), such
    /// as `firefox`: the same for every instance of an application, and a fallback for its icon
    /// when it gives no [`desktop_entry`](Self::desktop_entry).
    pub app: String,
    /// What to call it, such as `Mozilla Firefox` (`Identity`); empty when it doesn't say.
    pub identity: String,
    /// Its desktop entry's name without `.desktop`, such as `firefox` (`DesktopEntry`): the key to
    /// its icon. Empty when it doesn't say.
    pub desktop_entry: String,
    /// Whether it's playing, paused, or stopped.
    pub status: PlaybackStatus,
    /// How it repeats; `None` when it doesn't support repeating.
    pub loop_status: Option<LoopStatus>,
    /// Whether it plays in random order; `None` when it doesn't support that.
    pub shuffle: Option<bool>,
    /// Its own volume, 0 silent and 1 full (`Volume`); `None` when it has none.
    pub volume: Option<f64>,
    /// How fast it plays, 1 at normal speed; always positive and finite.
    pub rate: f64,
    /// What it lets the user do.
    pub can: Capabilities,
    /// The current track.
    pub track: Track,
    /// Where in the track it was when last read; `None` when it doesn't report a position.
    pub position: Option<Position>,
    /// The track's art, decoded, once its file has been read; `None` without a readable one.
    pub art: Option<Pixels>,
}

impl Player {
    /// Where in the track it is at `now`: the position read, plus the time since at [`rate`]
    /// while it's playing, at most the track's length. `None` when the position isn't known.
    ///
    /// MPRIS signals no position changes, only jumps (`Seeked`), so a position shown as it moves
    /// is computed: a UI that shows one calls this with [`Timestamp::now`] on a clock tick of its
    /// own, only while the position is visible and the player is
    /// [`Playing`](PlaybackStatus::Playing). Every change of status or rate, every jump, every
    /// new track and every command starts the computation again from where the player is then.
    ///
    /// [`rate`]: Self::rate
    pub fn position_at(&self, now: Timestamp) -> Option<Duration> {
        Some(self.position?.at(
            now,
            self.status == PlaybackStatus::Playing,
            self.rate,
            self.track.length,
        ))
    }
}

/// A position as read from a player, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// How far into the track playback was.
    pub elapsed: Duration,
    /// When it was read.
    pub read_at: Timestamp,
}

impl Position {
    /// Where in the track playback is at `now`: this position, plus the time since it was read at
    /// `rate` while `playing`, at most the track's `length`. A clock before the read or a rate that
    /// isn't usable doesn't move it backwards.
    pub(crate) fn at(
        self,
        now: Timestamp,
        playing: bool,
        rate: f64,
        length: Option<Duration>,
    ) -> Duration {
        let mut elapsed = self.elapsed;
        if playing {
            let since = now.0.saturating_sub(self.read_at.0);
            let advanced = Duration::try_from_secs_f64(since.as_secs_f64() * rate).unwrap_or(since);
            elapsed = elapsed.saturating_add(advanced);
        }
        match length {
            Some(length) => elapsed.min(length),
            None => elapsed,
        }
    }
}

/// A reading of the system's monotonic clock (`CLOCK_MONOTONIC`), which counts from boot, never
/// jumps, and stands still while the machine is suspended, as playback does. Comparable across
/// threads and processes on the same machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub Duration);

impl Timestamp {
    /// The clock's time now.
    pub fn now() -> Self {
        let now = clock_gettime(ClockId::Monotonic);
        // never negative: the clock counts from boot
        let seconds = Duration::from_secs(u64::try_from(now.tv_sec).unwrap_or(0));
        let nanoseconds = Duration::from_nanos(u64::try_from(now.tv_nsec).unwrap_or(0));
        Self(seconds.saturating_add(nanoseconds))
    }
}

/// Whether a player plays. An unknown status counts as stopped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "MediaPlaybackStatus")]
pub enum PlaybackStatus {
    /// Playing.
    Playing,
    /// Paused, where it would resume.
    Paused,
    /// Stopped, or the player doesn't say.
    #[default]
    Stopped,
}

/// How a player repeats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "MediaLoopStatus")]
pub enum LoopStatus {
    /// It doesn't repeat.
    #[default]
    Off,
    /// It repeats the current track.
    Track,
    /// It repeats the playlist.
    Playlist,
}

impl LoopStatus {
    /// The value on the bus.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "None",
            Self::Track => "Track",
            Self::Playlist => "Playlist",
        }
    }
}

/// What a player lets the user do; a player that says nothing allows nothing.
#[expect(
    clippy::struct_excessive_bools,
    reason = "MPRIS's capability flags, one property each"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "MediaCapabilities")]
pub struct Capabilities {
    /// Whether it takes commands at all.
    pub control: bool,
    /// Whether it can be told to play.
    pub play: bool,
    /// Whether it can be told to pause.
    pub pause: bool,
    /// Whether it can skip to the next track.
    pub next: bool,
    /// Whether it can go back to the previous track.
    pub previous: bool,
    /// Whether it can jump within the track.
    pub seek: bool,
    /// Whether it can bring its window to the front.
    pub raise: bool,
}

/// The track a player is on, from its `Metadata`. A field the player doesn't send, or sends with
/// the wrong type, is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Track {
    /// `mpris:trackid`; `None` without a track (MPRIS's `…/TrackList/NoTrack`).
    pub id: Option<TrackId>,
    /// `xesam:title`.
    pub title: String,
    /// `xesam:artist`, sent as a list of names or, by some players, a single one.
    pub artists: Vec<String>,
    /// `xesam:album`.
    pub album: String,
    /// `mpris:length`; `None` when unknown, as for a stream.
    pub length: Option<Duration>,
    /// `mpris:artUrl` as the player sends it: usually `file://` or `https://`; empty for a file
    /// of a player that is sandboxed or can't be checked.
    pub art_url: String,
    /// The file of a `file://` `mpris:artUrl` as a plain path; empty when there
    /// is none: another scheme, a host, a query, or a player that is sandboxed or can't be
    /// checked.
    pub art_file: String,
    /// `xesam:url`, the media's location.
    pub url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn at(seconds: u64) -> Timestamp {
        Timestamp(Duration::from_secs(seconds))
    }

    fn player(status: PlaybackStatus, rate: f64, length: Option<Duration>) -> Player {
        Player {
            status,
            rate,
            track: Track {
                length,
                ..Track::default()
            },
            position: Some(Position {
                elapsed: 10 * SECOND,
                read_at: at(100),
            }),
            ..Player::default()
        }
    }

    #[test]
    fn a_playing_position_moves_with_the_clock_at_the_rate() {
        let normal = player(PlaybackStatus::Playing, 1.0, Some(300 * SECOND));
        assert_eq!(normal.position_at(at(100)), Some(10 * SECOND));
        assert_eq!(normal.position_at(at(105)), Some(15 * SECOND));
        let fast = player(PlaybackStatus::Playing, 1.5, Some(300 * SECOND));
        assert_eq!(fast.position_at(at(104)), Some(16 * SECOND));
    }

    #[test]
    fn a_paused_or_stopped_position_stays_where_it_was_read() {
        for status in [PlaybackStatus::Paused, PlaybackStatus::Stopped] {
            let player = player(status, 1.0, Some(300 * SECOND));
            assert_eq!(player.position_at(at(160)), Some(10 * SECOND));
        }
    }

    #[test]
    fn a_position_stops_at_the_end_of_the_track_but_not_of_a_stream() {
        let track = player(PlaybackStatus::Playing, 1.0, Some(30 * SECOND));
        assert_eq!(track.position_at(at(200)), Some(30 * SECOND));
        let stream = player(PlaybackStatus::Playing, 1.0, None);
        assert_eq!(stream.position_at(at(200)), Some(110 * SECOND));
    }

    #[test]
    fn a_clock_before_the_read_or_a_broken_rate_doesnt_move_it_backwards() {
        let player = player(PlaybackStatus::Playing, 1.0, None);
        assert_eq!(player.position_at(at(50)), Some(10 * SECOND));
        let mut broken = player.clone();
        broken.rate = f64::NAN;
        assert_eq!(broken.position_at(at(102)), Some(12 * SECOND));
        broken.rate = -2.0;
        assert_eq!(broken.position_at(at(102)), Some(12 * SECOND));
    }

    #[test]
    fn without_a_position_there_is_none_to_move() {
        let mut player = player(PlaybackStatus::Playing, 1.0, None);
        player.position = None;
        assert_eq!(player.position_at(at(200)), None);
    }

    #[test]
    fn the_clock_runs_forward() {
        let first = Timestamp::now();
        assert!(first.0 > Duration::ZERO);
        assert!(Timestamp::now() >= first);
    }
}
