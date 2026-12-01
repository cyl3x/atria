//! The media service: every MPRIS player on the session bus, its track, and its controls.
//!
//! [`Media`] publishes one [`MediaState`]. The crate owns the `Media` global of the `@atria`
//! library: [`MediaView`] is what it shows, and `ui/media.slint` is generated from it. D-Bus types
//! stay private; the state is plain data.
//!
//! - **Players** are the bus names `org.mpris.MediaPlayer2.*` on the session bus the service is
//!   given ([`Backends`]), each the object `/org/mpris/MediaPlayer2` of the name's owner. They are
//!   followed only while a counting window reads `players`, `active` or `position`; without one the
//!   service holds a connection and nothing else. A name that changes owner is a new player. Calls
//!   go to the owner's unique name, so they can't activate anything or reach a newcomer under the
//!   same name. Players found together are ordered by their unique names, which the bus numbers as
//!   connections come. An instance suffix (`.instance7389`, Firefox's `.instance_1_23`) stays in
//!   the name, which keys the player; `app` is the name without prefix and suffix. A connection may
//!   own several names, which are players of their own: at most four per connection and 32 in all
//!   are followed.
//! - **Signals:** the mirror applies the values a `PropertiesChanged` of the root or the player
//!   interface carries, only for the properties the service reads. It reads again only what a
//!   signal invalidates, and drops one whose arguments don't parse. Reads and calls are tasks of
//!   the actor with a 5 s timeout: a player that hangs keeps what was read last and holds up no
//!   other.
//! - **Ready gate:** a player is listed once its player interface has been read; one whose
//!   `GetAll` fails is read again at its next signal. The first state after the following starts
//!   waits until every player found has answered or timed out.
//! - **Position without a timer:** MPRIS signals jumps (`Seeked`), not the position as it moves,
//!   and `Position` doesn't emit `PropertiesChanged`. The service keeps it apart from the mirror's
//!   values, with when it was read ([`Timestamp`]) and the rate. A `Position` that is new in the
//!   mirror is where the player is now, and makes a read that began before it stale; a change of
//!   status or rate moves the kept position on to now at the old rate; `Seeked` sets it; a new
//!   track, or an action that can move the player in its track, asks the player. The positions of
//!   the first batch are stamped from before the service waited for the players, so a slow player
//!   doesn't shift the others'. [`Player::position_at`] computes the position at a time;
//!   [`MediaState::position`] is the active player's, which moves while a counting window reads
//!   `position` and some player plays, on the services thread's shared wakeups.
//! - **Active player:** the service keeps when each player last started or stopped playing, which
//!   orders [`MediaState::players`]; the names of one connection count as one. A stopped player
//!   is never active, so there may be none. Only playerctld's mirror is left out of the list.
//! - **Lenient properties:** a property missing or of the wrong type takes its default and never
//!   fails the player: `None` for those MPRIS makes optional or players leave out (`LoopStatus`,
//!   `Shuffle`, `Volume`, `Position`), off for the capability flags, stopped for an unknown status
//!   (any case), 1 for a missing, zero, or negative rate. Metadata: `mpris:trackid` as an object
//!   path or, as Spotify has sent it, a string, with `…/TrackList/NoTrack` as none; `mpris:length`
//!   as any integer type (`x`, Spotify's `t`), unknown when not positive; `xesam:artist` as a list
//!   or a single string, without empty names; values wrapped in another variant are unwrapped, and
//!   metadata that isn't `a{sv}` is read as far as its entries fit.
//! - **Actions** name the player by its bus name; one for a player that isn't listed is dropped.
//!   Each is a call as MPRIS has it, and a player may ignore one its capabilities rule out; a
//!   refusal is logged. Calls to one aspect of a player ([`Facet`]) run in order, and a newer one
//!   replaces one that waits for a player that doesn't answer. `SetPosition` carries the track id
//!   the UI showed and is dropped once the track has changed; a track id that isn't an object path
//!   (Spotify's) or none goes as `Seek` by the distance from the computed position, and is dropped
//!   while the position is unknown. Volume is absolute: below 0 is 0, a value that isn't finite is
//!   dropped.
//! - **Art** is `mpris:artUrl` as text, as `art-url`. The file of a `file://` URL (an empty or
//!   `localhost` host, no query or fragment, a percent-decoded absolute path without a NUL) is a
//!   plain path, and its picture is decoded on the blocking pool (`atria-pictures`, which reads
//!   only regular files under its size caps) at most 512 pixels on the longer side, once per file a
//!   player names. Remote images aren't fetched. A player whose connection is sandboxed (Flatpak
//!   or Snap, as `is_sandboxed` of atria-dbus tells, once when the connection appears) or can't be
//!   checked gets no picture, and a `file://` URL or a path is empty in `art-url`, so the shell
//!   can't be made to show a file it can't read itself. Other schemes pass.
//! - **Playerctld** (`org.mpris.MediaPlayer2.playerctld`) mirrors another player: it is never
//!   listed. Other mirrors (Plasma's browser integration) show as players of their own.
//! - **Not handled:** the `TrackList` and `Playlists` interfaces; `OpenUri`, `Quit`, and setting
//!   the rate aren't actions.
//! - **Recovery:** every [`Error`] is retried. No players is an available service with an empty
//!   list.

mod error;
mod props;
mod service;
mod state;
mod tracked;
mod view;

pub use error::Error;
pub use service::{Backends, Media};
pub use state::{
    Capabilities, LoopStatus, MediaState, PlaybackStatus, Player, PlayerName, Position, Timestamp,
    Track, TrackId,
};
pub use view::{
    Facet, Lane, MediaImages, MediaPlayerRow, MediaTrackRow, MediaView, Next, PositionOf, Previous,
    Raise, Seek, SeekOffset, SetLoopStatus, SetPosition, SetShuffle, SetStatus, SetVolume,
};
