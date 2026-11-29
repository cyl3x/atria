//! The media service: every MPRIS player on the session bus, its track, and its controls.
//!
//! [`Media`] is an actor that publishes one [`MediaState`] snapshot. Players are found by their
//! bus names (`org.mpris.MediaPlayer2.*`) and mirrored with `atria-dbus`: the state is a function
//! of the mirror, which signals keep current, so it holds the player's own values. Each player's
//! position is published with when it was read and its rate ([`Player::position_at`]), and the
//! state carries the active player's position computed when the state was made. Actions are
//! absolute and name the player by its bus name. Album art is the URL as the player sends it and,
//! for a local file, the picture decoded off the UI thread. D-Bus types stay private: the state is
//! plain data. The crate also owns the `Media` global of the `@atria` library: [`MediaView`] is
//! what it shows, and `ui/media.slint` is generated from it.
//!
//! # Notes
//!
//! - **Players** are the bus names `org.mpris.MediaPlayer2.*` on the session bus the service is
//!   given ([`Backends`]), each the object `/org/mpris/MediaPlayer2` of the name's owner. They
//!   are followed only while a counting window reads `players`, `active` or `position`; without
//!   one the service holds a connection and nothing else. `Owners::follow` with
//!   `Name::Namespace("org.mpris.MediaPlayer2")` (atria-dbus) subscribes to `NameOwnerChanged`
//!   before it reads who owns them, and a name that changes owner is a new player. Calls go to
//!   the owner's unique name: they can't activate anything or reach a newcomer under the same
//!   name. Players found together are ordered by their unique names, which the bus numbers as
//!   connections come. The instance suffix of several instances (`.instance7389` as the
//!   specification suggests, Firefox's `.instance_1_23`, Chromium's) stays in the name, which keys
//!   the player; `app` is the name without the prefix and the suffix, the same for every instance
//!   and a fallback for the icon when `DesktopEntry` is missing. A connection may own several
//!   names, which are players of their own that share its objects: at most four per connection
//!   and 32 in all are followed.
//! - **Signals:** the mirror subscribes to the signals of each player's connection and applies
//!   the values a `PropertiesChanged` of the root or the player interface carries, only for the
//!   properties the service reads; it reads again only what a signal invalidates, and drops one
//!   whose arguments don't parse. `Seeked` sets the position. Reads and calls are tasks of the
//!   actor with a 5 s timeout: a player that hangs keeps what was read last and holds up no
//!   other.
//! - **Ready gate:** a player is listed once its player interface has been read; one whose
//!   `GetAll` fails is read again at its next signal. The first state after the following starts
//!   waits until every player found has answered or timed out.
//! - **Position without a timer:** MPRIS signals jumps (`Seeked`, which carries the new
//!   position), not the position as it moves, and `Position` doesn't emit `PropertiesChanged`.
//!   The service keeps it apart from the mirror's values, published with when it was read
//!   (`Timestamp`: `CLOCK_MONOTONIC`, which stands still during suspend as playback does and
//!   compares across processes) and the rate. A `Position` that is new in the mirror (the first
//!   read, or one a signal carries) is where the player is now, and makes a read that began
//!   before it stale; a change of status or rate moves the kept position on to now at the old
//!   rate; `Seeked` sets it; and a new track, or an action that can move the player in its
//!   track, asks the player (`Properties.Get` of `Position`, not a `GetAll`). A read that began
//!   before a jump is dropped. The positions of the first batch are stamped from before the
//!   service waited for the players, so a player that is slow to answer doesn't shift the
//!   others'. `Player::position_at(now)` adds the time since at the rate while playing, up to
//!   the track's length. In a config that's `Media.position`, the active player's, which moves
//!   at the rate the windows read it at (`Media.position-every`, a second by default). A player's
//!   own position is `Media.position-of(player-id)`, answered once per second while a binding asks.
//! - **The clock of the position** runs once per interval while a counting window reads
//!   `position` and some player plays, on the services thread's shared wakeups: nothing runs
//!   otherwise.
//! - **Active player:** the list is in order, the active one first: those playing, the one that
//!   started last first; then those that played, the one that stopped last first; then those
//!   never seen playing, in the order they appeared. The service keeps when each player last
//!   started or stopped playing, which orders it; the names of one connection count as one.
//!   [`MediaState::active`] (`Media.active`) is the playing player that started last, else the
//!   first paused one in that order (the one that paused last, or one first seen paused); a
//!   stopped player never counts, so there may be none. Nobody is hidden from the list but
//!   playerctld's mirror.
//! - **Lenient properties:** a property missing or of the wrong type takes its default, never
//!   failing the player: `None` for those MPRIS makes optional or players leave out
//!   (`LoopStatus`, `Shuffle`, `Volume`, `Position`), off for the capability flags, stopped for
//!   an unknown status (any case), 1 for a missing, zero, or negative rate. Metadata:
//!   `mpris:trackid` as an object path or, as Spotify has sent it, a string, with
//!   `…/TrackList/NoTrack` as none; `mpris:length` as any integer type (`x`, Spotify's `t`),
//!   unknown when not positive; `xesam:artist` as a list or a single string, without empty
//!   names; values wrapped in another variant are unwrapped, and metadata that isn't `a{sv}` is
//!   read as far as its entries fit.
//! - **Actions** name the player by its bus name; one for a player that isn't listed is dropped.
//!   Each is a call as MPRIS has it, and a player may ignore one its capabilities rule out; a
//!   refusal is logged. Calls to one aspect of a player (transport, position, volume,
//!   repeat, shuffle, window) run in order, and a newer one replaces one that waits for a player
//!   that doesn't answer. `SetPosition` carries the track id the UI showed and
//!   is dropped once the track has changed; a track id that isn't an object path (Spotify's) or
//!   none goes as `Seek` by the distance from the computed position, and is dropped while the
//!   position is unknown. Volume is absolute: below 0 is 0, a value that isn't finite is dropped.
//! - **Art** is `mpris:artUrl` as text, usually `file://` or `https://`, as `art-url`. The file of
//!   a `file://` URL (an empty or `localhost` host, no query or fragment, a percent-decoded
//!   absolute path without a NUL) is a plain path, and its picture is decoded
//!   on the blocking pool (`atria-pictures`, which reads only regular files under its size caps)
//!   at most 512 pixels on the longer side, once per file a player names; the view shows it as
//!   `art`, made into one image per player while the pixels stay the same. Fetching remote images
//!   isn't done. A player whose connection is sandboxed (Flatpak or Snap, as atria-dbus's `is_sandboxed`
//!   tells, once when the connection appears) or can't be checked gets no picture, and a
//!   `file://` URL or a path is empty in `art-url`, so it can't make the shell show a file it
//!   can't read itself. Other schemes pass in `art-url`.
//! - **Playerctld** (`org.mpris.MediaPlayer2.playerctld`) mirrors another player: it is left out
//!   of the list altogether and never active. Other mirrors (Plasma's browser integration) are
//!   not handled and show as players of their own.
//! - **Not handled:** the `TrackList` and `Playlists` interfaces aren't read; `OpenUri`, `Quit`,
//!   and setting the rate aren't actions.
//! - **Recovery:** every error is `Retry`, such as a bus that can't be reached or closes the
//!   connection. No players is an available service with an empty list.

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
