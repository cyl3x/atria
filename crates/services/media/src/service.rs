//! The [`Media`] service, an actor: while a counting window reads the players, it follows the bus
//! names of MPRIS players, mirrors the properties of each, keeps where each is in its track, and
//! turns actions into calls on the player.
//!
//! **What holds the actor up:** actions and position reads go to the players on calls of their
//! own (ordered per player, [`Ctx::spawn_in`] for actions), so a player that doesn't answer holds
//! up no other and nothing else. The start of the following, a player appearing, and a connection
//! checked for a sandbox run on the actor, each call bounded by the 5 s timeout: the following
//! starts by waiting for the players found to answer or time out, so the first state lists them
//! all, and actions wait meanwhile.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;
use atria_core::{Pixels, error_chain};
use atria_dbus::{Bus, Changes, Mirror, Name, Owners, is_sandboxed};
use tracing::{debug, warn};
use zbus::names::{InterfaceName, MemberName};
use zbus::{Connection, Message, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::Error;
use crate::props::{self, PATH, PLAYER, ROOT};
use crate::state::{
    LoopStatus, MediaState, PlaybackStatus, Player, PlayerName, Timestamp, TrackId,
};
use crate::tracked::{self, Tracked};
use crate::view::{
    Facet, Lane, MediaView, Next, PositionOf, Previous, Raise, Seek, SetLoopStatus, SetPosition,
    SetShuffle, SetStatus, SetVolume,
};

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Every bus name of a player is in this namespace.
const MPRIS: Name = Name::Namespace(ROOT);
/// The longest side of a decoded cover, in pixels: larger ones are shrunk.
const ART_SIDE: u32 = 512;

/// Where the service finds its backends. Explicit, so that a test can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the session bus, which the players are on.
    pub session_bus: String,
    /// Where `/proc` is, which tells a sandboxed player from another.
    pub proc: PathBuf,
}

impl Backends {
    /// The machine's own: the session bus at `$DBUS_SESSION_BUS_ADDRESS` or, where that's unset,
    /// the standard address, and `/proc`.
    #[must_use]
    pub fn session() -> Self {
        Self {
            session_bus: atria_dbus::session_bus_address(),
            proc: PathBuf::from("/proc"),
        }
    }
}

/// The media service. A run connects to the session bus; while a counting window reads `players`,
/// `active` or `position` it follows the owners of `org.mpris.MediaPlayer2.*` names and mirrors
/// the root and player interfaces of each player (atria-dbus's `Mirror`, which reads each with
/// one `GetAll` and then applies the values a `PropertiesChanged` carries: a change costs no
/// read). A player is listed once its player interface has been read, and leaves with its bus
/// name's owner. A player that hangs keeps what was read last and holds up no other. A player is
/// an app: the mirror takes at most 8 MiB of a reply or signal body from it and keeps only
/// scalars, string arrays and the named entries of `Metadata`; at most 4 names of one connection
/// and 32 players in all are followed.
///
/// MPRIS doesn't signal the position as it moves, so the service keeps where each player was when
/// it last read it, and the state carries the active player's position computed at the moment the
/// state was made. It is kept up to date from what the player says: `Seeked`, a `Position` that
/// comes with a change, and a `Properties.Get` after a change of track and after each action that
/// can move it. The only timers make the position go on, at the rate the windows read it at, and
/// the asked positions go on, each only while a player plays.
///
/// Every failure, such as a bus that can't be reached or closes the connection, is
/// [`Recovery::Retry`](atria_core::Recovery).
pub struct Media {
    bus: Bus,
    proc: PathBuf,
    mirror: Mirror,
    /// The names of the players, while they are followed.
    owners: Option<Owners>,
    /// In the order they appeared, including those not read yet.
    players: Vec<Tracked>,
    next_serial: u64,
    /// Counts the players' starts and stops of playback.
    plays: u64,
    /// Whether the last state had a player that plays.
    playing: bool,
    /// The names of the players that play in the last state.
    playing_names: BTreeSet<String>,
    /// The players whose position is asked; each state answers them.
    asking: BTreeSet<String>,
}

impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Media")
            .field("players", &self.players.len())
            .finish_non_exhaustive()
    }
}

/// A position read that finished.
#[derive(Debug)]
struct PositionRead {
    serial: u64,
    epoch: u64,
    at: Timestamp,
    result: zbus::Result<OwnedVariant>,
}

/// A call on a player that finished.
#[derive(Debug)]
struct Called {
    serial: u64,
    call: Call,
    result: zbus::Result<()>,
}

/// A cover that was decoded, or couldn't be.
#[derive(Debug)]
struct ArtDecoded {
    serial: u64,
    file: String,
    pixels: Option<Pixels>,
}

#[service(
    state = MediaState,
    view = MediaView,
    queries(PositionOf),
    lane = Lane,
    queue = 32
)]
impl Media {
    async fn start(backends: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let bus = Bus::connect(&backends.session_bus)
            .await
            .map_err(Error::Bus)?;
        let mut mirror = Mirror::new(&bus);
        mirror.cap_bodies(props::MAX_BODY_BYTES);
        mirror.filter(ROOT, props::ROOT_PROPERTIES);
        mirror.filter(PLAYER, props::PLAYER_PROPERTIES);
        mirror.filter_entries(PLAYER, "Metadata", props::METADATA_KEYS);
        ctx.publish(MediaState::default());
        Ok(Self {
            bus,
            proc: backends.proc.clone(),
            mirror,
            owners: None,
            players: Vec::new(),
            next_serial: 0,
            plays: 0,
            playing: false,
            playing_names: BTreeSet::new(),
            asking: BTreeSet::new(),
        })
    }

    /// The players, their names and the mirror while a window reads them; the clock of the
    /// position while it is read and some player plays. Nothing at rest.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if demand.reads(MediaView::PLAYERS)
            || demand.reads(MediaView::ACTIVE)
            || demand.reads(MediaView::POSITION)
            || demand.queries::<PositionOf>().next().is_some()
        {
            work.held("players", Self::follow, Self::unfollow);
        }
        if self.owners.is_some() {
            work.source(
                "owners",
                |media: &mut Self, cx: &mut Context<'_>| {
                    media
                        .owners
                        .as_mut()
                        .map_or(Poll::Pending, |owners| owners.poll_changed(cx))
                },
                Self::owner_moved,
            )
            .stream("mirror", |media| &mut media.mirror, Self::mirror_changed);
        }
        if self.playing
            && let Some(rate) = demand.rate(MediaView::POSITION)
        {
            work.every("position", rate, Self::tick);
        }
        let asked: BTreeSet<String> = demand
            .queries::<PositionOf>()
            .map(|ask| ask.player_id.clone())
            .collect();
        if !asked.is_empty() {
            // a player that doesn't play is answered when asked and when its state changes; only
            // the clock of a playing one runs
            let moving: BTreeSet<String> = asked
                .iter()
                .filter(|id| self.playing_names.contains(*id))
                .cloned()
                .collect();
            if !moving.is_empty() {
                // one item for every player: one pass over the state answers them all
                work.every_with(
                    "positions",
                    Duration::from_secs(1),
                    moving,
                    Self::answer_positions,
                );
            }
            work.hold_for("asking", asked, Self::asked, Self::unasked);
        }
        work
    }

    #[action]
    fn set_status(&mut self, SetStatus { player_id, status }: SetStatus, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::SetStatus(status), ctx);
    }

    #[action]
    fn next(&mut self, Next { player_id }: Next, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::Next, ctx);
    }

    #[action]
    fn previous(&mut self, Previous { player_id }: Previous, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::Previous, ctx);
    }

    #[action]
    fn set_position(&mut self, action: SetPosition, ctx: &mut Ctx<Self>) {
        let SetPosition {
            player_id,
            track_id,
            position,
        } = action;
        let track = (!track_id.is_empty()).then_some(TrackId(track_id));
        self.command(player_id, Act::SetPosition { track, position }, ctx);
    }

    /// A seek by 0, or by something that isn't a number, asks nothing.
    #[action]
    fn seek(&mut self, Seek { player_id, offset }: Seek, ctx: &mut Ctx<Self>) {
        let Ok(distance) = Duration::try_from_secs_f64(offset.0.abs() / 1000.0) else {
            return;
        };
        let act = if distance.is_zero() {
            return;
        } else if offset.0 > 0.0 {
            Act::SeekForward(distance)
        } else {
            Act::SeekBackward(distance)
        };
        self.command(player_id, act, ctx);
    }

    #[action]
    fn set_volume(&mut self, SetVolume { player_id, volume }: SetVolume, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::SetVolume(volume), ctx);
    }

    #[action]
    fn set_loop_status(
        &mut self,
        SetLoopStatus {
            player_id,
            loop_status,
        }: SetLoopStatus,
        ctx: &mut Ctx<Self>,
    ) {
        self.command(player_id, Act::SetLoop(loop_status), ctx);
    }

    #[action]
    fn set_shuffle(&mut self, SetShuffle { player_id, shuffle }: SetShuffle, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::SetShuffle(shuffle), ctx);
    }

    #[action]
    fn raise(&mut self, Raise { player_id }: Raise, ctx: &mut Ctx<Self>) {
        self.command(player_id, Act::Raise, ctx);
    }
}

impl Media {
    /// Follows the players: subscribes to the names before it reads who owns them, waits for
    /// every player found to answer or time out, and publishes them. The positions read now are
    /// stamped from before the wait, so a player that doesn't answer doesn't delay the others'.
    async fn follow(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let started = Timestamp::now();
        self.owners = Some(
            Owners::follow(&self.bus, &[MPRIS])
                .await
                .map_err(Error::Bus)?,
        );
        self.follow_owners().await?;
        let changes = self.mirror.settle().await.map_err(Error::Bus)?;
        self.absorb(&changes, started, ctx);
        self.publish(ctx);
        Ok(())
    }

    /// Takes every player back, the mirror's objects with them.
    fn unfollow(&mut self, ctx: &mut Ctx<Self>) {
        self.owners = None;
        for tracked in self.players.drain(..) {
            self.mirror.forget(tracked.owner.inner());
        }
        self.playing = false;
        self.publish(ctx);
    }

    async fn owner_moved(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(Error::Bus)?;
        self.follow_owners().await?;
        self.publish(ctx);
        Ok(())
    }

    fn mirror_changed(
        &mut self,
        changes: Result<Changes, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.absorb(&changes.map_err(Error::Bus)?, Timestamp::now(), ctx);
        self.publish(ctx);
        Ok(())
    }

    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        self.publish(ctx);
    }

    /// Answers each player of `ids` with where it is now.
    fn answer_positions(&mut self, ids: &BTreeSet<String>, ctx: &mut Ctx<Self>) {
        let now = Timestamp::now();
        for id in ids {
            let position = position_of(ctx.published(), id, now);
            ctx.answer(
                &PositionOf {
                    player_id: id.clone(),
                },
                position,
            );
        }
    }

    /// The asked positions changed: they are answered once, and by each state after.
    fn asked(&mut self, asked: &BTreeSet<String>, ctx: &mut Ctx<Self>) {
        self.asking.clone_from(asked);
        self.answer_positions(asked, ctx);
    }

    fn unasked(&mut self, _asked: &BTreeSet<String>, _ctx: &mut Ctx<Self>) {
        self.asking.clear();
    }

    /// Follows the players to their current owners.
    async fn follow_owners(&mut self) -> Result<(), Error> {
        let Some(owners) = self.owners.take() else {
            return Ok(());
        };
        let followed = self.follow_to(&owners).await;
        self.owners = Some(owners);
        followed
    }

    /// A player whose name lost its owner or got a new one is dropped from the mirror, and one
    /// that appeared is read anew.
    async fn follow_to(&mut self, owners: &Owners) -> Result<(), Error> {
        let mut left = Vec::new();
        self.players.retain(|tracked| {
            let stays = owners.owner(&tracked.name.0) == Some(&tracked.owner);
            if !stays {
                debug!(player = %tracked.name, "left");
                left.push(tracked.owner.clone());
            }
            stays
        });
        // a connection may own several player names, which share its objects in the mirror
        for owner in left {
            if self.players.iter().all(|tracked| tracked.owner != owner) {
                self.mirror.forget(owner.inner());
            }
        }
        for (name, app, owner) in tracked::appeared(&self.players, owners.owners()) {
            debug!(player = name, %owner, "appeared");
            let path = ObjectPath::from_static_str_unchecked(PATH);
            for interface in [ROOT, PLAYER] {
                self.mirror
                    .track(owner.inner(), &path, interface)
                    .await
                    .map_err(Error::Bus)?;
            }
            let serial = self.next_serial;
            self.next_serial = self.next_serial.wrapping_add(1);
            let name = PlayerName(name.to_owned());
            let app = app.to_owned();
            let tracked = if let Some(sibling) =
                self.players.iter().find(|tracked| tracked.owner == *owner)
            {
                sibling.sibling(name, app, serial)
            } else {
                // once per connection: a player's process doesn't change under it
                let sandboxed =
                    is_sandboxed(self.bus.connection(), owner.as_str(), &self.proc).await;
                Tracked::new(name, app, owner.clone(), sandboxed, serial)
            };
            self.players.push(tracked);
        }
        Ok(())
    }

    /// Takes what the mirror changed: each player interface that changed is compared with what
    /// was known of it, as of `observed_at`, and a `Seeked` says where its player is.
    fn absorb(&mut self, changes: &Changes, observed_at: Timestamp, ctx: &mut Ctx<Self>) {
        let mut asked = Vec::new();
        for key in &changes.objects {
            if key.interface == PLAYER && key.path.as_str() == PATH {
                asked.extend(tracked::observe_owner(
                    &mut self.players,
                    &key.owner,
                    &self.mirror,
                    observed_at,
                    &mut self.plays,
                ));
            }
        }
        let now = Timestamp::now();
        for message in &changes.signals {
            self.signal(message, now);
        }
        for serial in asked {
            self.read_position(serial, ctx);
        }
    }

    /// A signal of a followed owner that the mirror doesn't know: `Seeked` jumps the position.
    fn signal(&mut self, message: &Message, now: Timestamp) {
        let header = message.header();
        let (Some(sender), Some(interface), Some(member)) =
            (header.sender(), header.interface(), header.member())
        else {
            return;
        };
        if InterfaceName::as_str(interface) != PLAYER
            || MemberName::as_str(member) != "Seeked"
            || header.path().is_none_or(|path| path.as_str() != PATH)
        {
            return;
        }
        let Ok((micros,)) = message.body().deserialize::<(i64,)>() else {
            debug!("a jump of an unexpected shape");
            return;
        };
        tracked::seeked(
            &mut self.players,
            sender.as_str(),
            props::duration(micros),
            now,
        );
    }

    /// Asks the player where it is: no signal announces that after a new track or an action.
    fn read_position(&mut self, serial: u64, ctx: &mut Ctx<Self>) {
        let Some(tracked) = self.players.iter().find(|tracked| tracked.serial == serial) else {
            return;
        };
        let (owner, epoch) = (tracked.owner.clone(), tracked.epoch);
        let connection = self.bus.connection().clone();
        ctx.spawn(
            async move {
                let result = async {
                    connection
                        .call_method(
                            Some(&owner),
                            PATH,
                            Some(PROPERTIES),
                            "Get",
                            &(PLAYER, "Position"),
                        )
                        .await?
                        .body()
                        .deserialize::<OwnedVariant>()
                }
                .await;
                PositionRead {
                    serial,
                    epoch,
                    at: Timestamp::now(),
                    result,
                }
            },
            Self::position_read,
        );
    }

    fn position_read(&mut self, read: PositionRead, ctx: &mut Ctx<Self>) {
        let PositionRead {
            serial,
            epoch,
            at,
            result,
        } = read;
        let Some(tracked) = self
            .players
            .iter_mut()
            .find(|tracked| tracked.serial == serial)
        else {
            return;
        };
        match result {
            Ok(value) => {
                if let Some(elapsed) = props::position_of(&value) {
                    tracked.position_read(epoch, elapsed, at);
                }
            }
            Err(error) => debug!(
                player = %tracked.name,
                error = error_chain(&error),
                "its position didn't read; keeping what was read last"
            ),
        }
        self.publish(ctx);
    }

    /// Sends `act` to the player `player`, on a call of its own.
    fn command(&mut self, player: String, act: Act, ctx: &mut Ctx<Self>) {
        let player = PlayerName(player);
        let Some(tracked) = self.players.iter().find(|tracked| tracked.name == player) else {
            debug!(%player, "no such player, dropped an action");
            return;
        };
        let Some(current) = tracked.player(&self.mirror) else {
            debug!(%player, "no such player, dropped an action");
            return;
        };
        let Some(call) = call(act, &current, Timestamp::now()) else {
            return;
        };
        debug!(%player, method = call.method(), "calling");
        let (serial, owner) = (tracked.serial, tracked.owner.clone());
        let connection = self.bus.connection().clone();
        ctx.spawn_in(
            Lane::Player(player, call.facet()),
            async move {
                let result = call.send(&connection, owner.as_str()).await;
                Called {
                    serial,
                    call,
                    result,
                }
            },
            Self::called,
        );
    }

    fn called(&mut self, done: Called, ctx: &mut Ctx<Self>) {
        let Called {
            serial,
            call,
            result,
        } = done;
        let Some(tracked) = self.players.iter().find(|tracked| tracked.serial == serial) else {
            return;
        };
        if let Err(error) = result {
            warn!(
                player = %tracked.name,
                method = call.method(),
                error = error_chain(&error),
                "the player refused an action"
            );
        }
        if call.moves_position() {
            // players don't signal every effect: a seek without Seeked, a position moved by Next
            self.read_position(serial, ctx);
        }
    }

    fn art_decoded(&mut self, done: ArtDecoded, ctx: &mut Ctx<Self>) {
        let ArtDecoded {
            serial,
            file,
            pixels,
        } = done;
        if let Some(tracked) = self
            .players
            .iter_mut()
            .find(|tracked| tracked.serial == serial)
        {
            tracked.art_decoded(&file, pixels);
            self.publish(ctx);
        }
    }

    /// Publishes the players with the active one's position as of now, and has the covers that
    /// aren't decoded yet decoded on the blocking pool.
    fn publish(&mut self, ctx: &mut Ctx<Self>) {
        let (mut state, art) = tracked::state(&self.mirror, &mut self.players);
        state.position = state
            .active()
            .and_then(|player| player.position_at(Timestamp::now()))
            .unwrap_or_default();
        self.playing_names = state
            .players
            .iter()
            .filter(|player| player.status == PlaybackStatus::Playing)
            .map(|player| player.name.0.clone())
            .collect();
        self.playing = !self.playing_names.is_empty();
        let now = Timestamp::now();
        for id in &self.asking {
            let position = position_of(&state, id, now);
            ctx.answer(
                &PositionOf {
                    player_id: id.clone(),
                },
                position,
            );
        }
        for (serial, file) in art {
            ctx.spawn_blocking(
                move || {
                    let pixels = atria_pictures::decoded(Path::new(&file), ART_SIDE);
                    ArtDecoded {
                        serial,
                        file,
                        pixels,
                    }
                },
                Self::art_decoded,
            );
        }
        ctx.publish(state);
    }
}

/// Where the player named `id` is in `state` at `now`; a stopped or unknown one is at 0.
fn position_of(state: &MediaState, id: &str, now: Timestamp) -> Duration {
    state
        .players
        .iter()
        .find(|player| player.name.0 == id)
        .filter(|player| player.status != PlaybackStatus::Stopped)
        .and_then(|player| player.position_at(now))
        .unwrap_or_default()
}

/// What an action asks of a player.
#[derive(Debug, Clone, PartialEq)]
enum Act {
    /// Reaches the status by play, pause or stop; nothing when the player is there already or
    /// can't.
    SetStatus(PlaybackStatus),
    Next,
    Previous,
    /// In the track `track`, which is what the player showed: dropped when it has moved on to
    /// another track since. A track id that isn't an object path, such as Spotify's
    /// `spotify:track:…`, or none at all can't go into MPRIS's `SetPosition`; then the player
    /// seeks by the distance from where it is now, and the action is dropped when its position
    /// isn't known.
    SetPosition {
        track: Option<TrackId>,
        position: Duration,
    },
    SeekForward(Duration),
    /// Before the start means the start.
    SeekBackward(Duration),
    /// Below 0 means 0, and a value that isn't finite is dropped.
    SetVolume(f64),
    SetLoop(LoopStatus),
    SetShuffle(bool),
    Raise,
}

/// A call on a player.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    /// A method of the player interface without arguments, such as `PlayPause`.
    Player(&'static str),
    SetPosition(OwnedObjectPath, i64),
    /// By microseconds, negative backward.
    Seek(i64),
    Set(Setting),
    Raise,
}

/// A property of the player interface to set.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Setting {
    Volume(f64),
    Loop(LoopStatus),
    Shuffle(bool),
}

impl Call {
    fn method(&self) -> &'static str {
        match self {
            Self::Player(method) => method,
            Self::SetPosition(..) => "SetPosition",
            Self::Seek(_) => "Seek",
            Self::Set(Setting::Volume(_)) => "Set Volume",
            Self::Set(Setting::Loop(_)) => "Set LoopStatus",
            Self::Set(Setting::Shuffle(_)) => "Set Shuffle",
            Self::Raise => "Raise",
        }
    }

    /// What of the player the call acts on.
    fn facet(&self) -> Facet {
        match self {
            Self::Player(_) => Facet::Transport,
            Self::SetPosition(..) | Self::Seek(_) => Facet::Position,
            Self::Set(Setting::Volume(_)) => Facet::Volume,
            Self::Set(Setting::Loop(_)) => Facet::Loop,
            Self::Set(Setting::Shuffle(_)) => Facet::Shuffle,
            Self::Raise => Facet::Raise,
        }
    }

    /// Whether the call can move the player in its track, so that it is asked where it is after.
    fn moves_position(&self) -> bool {
        matches!(
            self,
            Self::Player(_) | Self::SetPosition(..) | Self::Seek(_)
        )
    }

    /// Calls the player at its owner, `owner`.
    async fn send(&self, connection: &Connection, owner: &str) -> zbus::Result<()> {
        let destination = Some(owner);
        let reply = match self {
            Self::Player(method) => {
                connection
                    .call_method(destination, PATH, Some(PLAYER), *method, &())
                    .await
            }
            Self::SetPosition(track, position) => {
                connection
                    .call_method(
                        destination,
                        PATH,
                        Some(PLAYER),
                        "SetPosition",
                        &(track, *position),
                    )
                    .await
            }
            Self::Seek(offset) => {
                connection
                    .call_method(destination, PATH, Some(PLAYER), "Seek", &(*offset,))
                    .await
            }
            Self::Set(setting) => {
                let (name, value) = match *setting {
                    Setting::Volume(volume) => ("Volume", Variant::from(volume)),
                    Setting::Loop(status) => ("LoopStatus", Variant::from(status.as_str())),
                    Setting::Shuffle(shuffle) => ("Shuffle", Variant::from(shuffle)),
                };
                connection
                    .call_method(
                        destination,
                        PATH,
                        Some(PROPERTIES),
                        "Set",
                        &(PLAYER, name, value),
                    )
                    .await
            }
            Self::Raise => {
                connection
                    .call_method(destination, PATH, Some(ROOT), "Raise", &())
                    .await
            }
        };
        reply.map(drop)
    }
}

/// The call `act` takes on `player` at `now`; `None` when it's dropped (logged).
fn call(act: Act, player: &Player, now: Timestamp) -> Option<Call> {
    Some(match act {
        Act::SetStatus(status) => {
            if player.status == status {
                debug!(player = %player.name, "already there, dropped a playback status");
                return None;
            }
            let (method, offered) = match status {
                PlaybackStatus::Playing => ("Play", player.can.play),
                PlaybackStatus::Paused => ("Pause", player.can.pause),
                PlaybackStatus::Stopped => ("Stop", player.can.control),
            };
            if !offered {
                warn!(player = %player.name, method, "the player can't, left a playback status");
                return None;
            }
            Call::Player(method)
        }
        Act::Next => Call::Player("Next"),
        Act::Previous => Call::Player("Previous"),
        Act::SetPosition { track, position } => {
            if track != player.track.id {
                debug!(player = %player.name, "the track has changed, dropped a position");
                return None;
            }
            let target = micros(position);
            if let Some(track) = track.and_then(|id| OwnedObjectPath::try_from(id.0).ok()) {
                Call::SetPosition(track, target)
            } else {
                let Some(current) = player.position_at(now) else {
                    debug!(player = %player.name, "no position to seek from, dropped a position");
                    return None;
                };
                Call::Seek(target.saturating_sub(micros(current)))
            }
        }
        Act::SeekForward(by) => Call::Seek(micros(by)),
        Act::SeekBackward(by) => Call::Seek(micros(by).saturating_neg()),
        Act::SetVolume(volume) => {
            if !volume.is_finite() {
                debug!(player = %player.name, "a volume that isn't finite, dropped");
                return None;
            }
            Call::Set(Setting::Volume(volume.max(0.0)))
        }
        Act::SetLoop(status) => Call::Set(Setting::Loop(status)),
        Act::SetShuffle(shuffle) => Call::Set(Setting::Shuffle(shuffle)),
        Act::Raise => Call::Raise,
    })
}

/// A duration in MPRIS's microseconds.
fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Capabilities, Position, Track};

    const SECOND: Duration = Duration::from_secs(1);

    fn player(id: Option<&str>, status: PlaybackStatus) -> Player {
        Player {
            name: PlayerName("org.mpris.MediaPlayer2.test".into()),
            status,
            rate: 1.0,
            track: Track {
                id: id.map(|id| TrackId(id.into())),
                length: Some(300 * SECOND),
                ..Track::default()
            },
            position: Some(Position {
                elapsed: 10 * SECOND,
                read_at: Timestamp(100 * SECOND),
            }),
            ..Player::default()
        }
    }

    fn set_position(id: Option<&str>, seconds: u64) -> Act {
        Act::SetPosition {
            track: id.map(|id| TrackId(id.into())),
            position: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn a_position_in_a_track_with_an_object_path_is_set_absolutely() {
        let player = player(Some("/org/mpd/Tracks/1"), PlaybackStatus::Playing);
        assert_eq!(
            call(
                set_position(Some("/org/mpd/Tracks/1"), 30),
                &player,
                Timestamp(105 * SECOND)
            ),
            Some(Call::SetPosition(
                OwnedObjectPath::try_from("/org/mpd/Tracks/1").unwrap(),
                30_000_000
            ))
        );
    }

    #[test]
    fn a_position_in_another_track_is_dropped() {
        let player = player(Some("/org/mpd/Tracks/2"), PlaybackStatus::Playing);
        let now = Timestamp(105 * SECOND);
        assert_eq!(
            call(set_position(Some("/org/mpd/Tracks/1"), 30), &player, now),
            None
        );
        assert_eq!(call(set_position(None, 30), &player, now), None);
    }

    #[test]
    fn without_an_object_path_the_player_seeks_from_where_it_is_now() {
        let spotify = player(Some("spotify:track:abc"), PlaybackStatus::Playing);
        // 10 s read at 100 s, so at 15 s by 105 s
        assert_eq!(
            call(
                set_position(Some("spotify:track:abc"), 30),
                &spotify,
                Timestamp(105 * SECOND)
            ),
            Some(Call::Seek(15_000_000))
        );
        let untracked = player(None, PlaybackStatus::Paused);
        assert_eq!(
            call(set_position(None, 4), &untracked, Timestamp(105 * SECOND)),
            Some(Call::Seek(-6_000_000))
        );
        let mut unknown = player(None, PlaybackStatus::Paused);
        unknown.position = None;
        assert_eq!(
            call(set_position(None, 4), &unknown, Timestamp(105 * SECOND)),
            None
        );
    }

    #[test]
    fn a_playback_status_is_reached_by_the_call_that_gets_there() {
        let can = Capabilities {
            control: true,
            play: true,
            pause: true,
            ..Capabilities::default()
        };
        let mut player = player(None, PlaybackStatus::Playing);
        player.can = can;
        let now = Timestamp::default();
        let set = |status| call(Act::SetStatus(status), &player, now);
        assert_eq!(set(PlaybackStatus::Playing), None, "already there");
        assert_eq!(set(PlaybackStatus::Paused), Some(Call::Player("Pause")));
        assert_eq!(set(PlaybackStatus::Stopped), Some(Call::Player("Stop")));
        player.status = PlaybackStatus::Paused;
        assert_eq!(
            call(Act::SetStatus(PlaybackStatus::Playing), &player, now),
            Some(Call::Player("Play"))
        );
        player.can = Capabilities::default();
        for status in [PlaybackStatus::Playing, PlaybackStatus::Stopped] {
            assert_eq!(call(Act::SetStatus(status), &player, now), None);
        }
    }

    #[test]
    fn seeks_go_by_microseconds_and_volumes_stay_numbers() {
        let player = player(None, PlaybackStatus::Playing);
        let now = Timestamp::default();
        assert_eq!(
            call(Act::SeekForward(5 * SECOND), &player, now),
            Some(Call::Seek(5_000_000))
        );
        assert_eq!(
            call(Act::SeekBackward(5 * SECOND), &player, now),
            Some(Call::Seek(-5_000_000))
        );
        assert_eq!(
            call(Act::SetVolume(-0.5), &player, now),
            Some(Call::Set(Setting::Volume(0.0)))
        );
        assert_eq!(call(Act::SetVolume(f64::NAN), &player, now), None);
        assert_eq!(
            call(Act::SetLoop(LoopStatus::Off), &player, now).map(|call| call.method()),
            Some("Set LoopStatus")
        );
    }

    #[test]
    fn only_a_call_that_can_move_the_player_asks_where_it_is_after() {
        let moving = [
            Call::Player("Next"),
            Call::SetPosition(OwnedObjectPath::try_from("/a").unwrap(), 1),
            Call::Seek(1),
        ];
        assert!(moving.iter().all(Call::moves_position));
        let staying = [
            Call::Set(Setting::Volume(0.5)),
            Call::Set(Setting::Loop(LoopStatus::Off)),
            Call::Set(Setting::Shuffle(true)),
            Call::Raise,
        ];
        assert!(staying.iter().all(|call| !call.moves_position()));
    }

    mod handlers {
        use std::sync::{Arc, Mutex};

        use atria_core::actor::{Actor as _, Demand, DemandOf};

        use atria_test_support::PrivateBus;
        use zbus::{connection, interface};

        use super::*;

        const NAME: &str = "org.mpris.MediaPlayer2.fake";

        struct FakeRoot {
            identity: &'static str,
        }

        #[interface(name = "org.mpris.MediaPlayer2")]
        impl FakeRoot {
            #[zbus(property)]
            fn identity(&self) -> String {
                self.identity.into()
            }
        }

        struct FakePlayer {
            calls: Arc<Mutex<Vec<String>>>,
            status: &'static str,
            position: i64,
        }

        #[interface(name = "org.mpris.MediaPlayer2.Player")]
        impl FakePlayer {
            #[zbus(property)]
            fn playback_status(&self) -> String {
                self.status.into()
            }

            #[zbus(property)]
            fn position(&self) -> i64 {
                self.position
            }

            #[zbus(property)]
            fn can_pause(&self) -> bool {
                self.status == "Playing"
            }

            fn pause(&self) {
                self.calls.lock().unwrap().push("Pause".into());
            }
        }

        async fn serve(bus: &PrivateBus) -> (Connection, Arc<Mutex<Vec<String>>>) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let connection = connection::Builder::address(bus.address.as_str())
                .name(NAME)
                .serve_at(PATH, FakeRoot { identity: "fake" })
                .serve_at(
                    PATH,
                    FakePlayer {
                        calls: Arc::clone(&calls),
                        status: "Playing",
                        position: 42_000_000,
                    },
                )
                .build()
                .await
                .unwrap();
            (connection, calls)
        }

        async fn started(bus: &PrivateBus) -> (Media, Ctx<Media>) {
            let mut ctx = Ctx::detached();
            let backends = Backends {
                session_bus: bus.address.clone(),
                proc: PathBuf::from("/nonexistent"),
            };
            let media = Media::start(&backends, &mut ctx).await.unwrap();
            (media, ctx)
        }

        #[tokio::test]
        async fn a_handler_is_a_method_and_its_calls_settle_into_the_ctx() {
            let bus = PrivateBus::start();
            let (_player, calls) = serve(&bus).await;
            let (mut media, mut ctx) = started(&bus).await;
            assert_eq!(ctx.published().players, [], "nothing is followed at rest");

            media.follow(&mut ctx).await.unwrap();
            let players = &ctx.published().players;
            assert_eq!(players.len(), 1);
            assert_eq!(players[0].identity, "fake");
            // read at 42 s, and the state is made at once after
            let position = ctx.published().position;
            assert!(
                position >= 42 * SECOND && position < 43 * SECOND,
                "{position:?}"
            );

            let set = |status| SetStatus {
                player_id: NAME.into(),
                status,
            };
            media.set_status(set(PlaybackStatus::Playing), &mut ctx);
            media.set_status(set(PlaybackStatus::Paused), &mut ctx);
            Ctx::settle(&mut media, &mut ctx).await.unwrap();
            assert_eq!(*calls.lock().unwrap(), ["Pause"]);

            media.unfollow(&mut ctx);
            assert_eq!(*ctx.published(), MediaState::default());
        }

        fn reading(players: bool, position: Option<Duration>) -> DemandOf<Media> {
            let mut demand = Demand::default();
            if players {
                demand = demand.read(MediaView::PLAYERS);
            }
            if let Some(rate) = position {
                demand = demand.read_every(MediaView::POSITION, rate);
            }
            demand
        }

        fn asking(ids: &[&str]) -> DemandOf<Media> {
            ids.iter().fold(Demand::default(), |demand, id| {
                demand.query(PositionOf {
                    player_id: (*id).into(),
                })
            })
        }

        #[tokio::test]
        async fn the_positions_asked_are_answered_once_and_ticked_only_while_one_plays() {
            let bus = PrivateBus::start();
            let (_player, _calls) = serve(&bus).await;
            let (mut media, mut ctx) = started(&bus).await;
            let asked = ["b", "a", "b"];
            assert_eq!(
                media.work_for(&asking(&asked)).described(),
                ["players[()](held, ())", "asking[{\"a\", \"b\"}](held, ())"],
                "nothing plays: answered once, no clock"
            );
            assert_eq!(
                media.work_for(&asking(&[])).described(),
                Vec::<String>::new()
            );

            media.follow(&mut ctx).await.unwrap();
            let fake = NAME;
            let both = [fake, "a"];
            let playing = media.work_for(&asking(&both)).described();
            assert!(
                playing.contains(&format!("positions[()](1s, {{\"{fake}\"}})")),
                "{playing:?}"
            );
            let paused = media.work_for(&asking(&["a"])).described();
            assert!(!paused.iter().any(|item| item.starts_with("positions")));

            let asked = BTreeSet::from([fake.to_owned()]);
            media.asked(&asked, &mut ctx);
            assert_eq!(media.asking, asked);
            media.unasked(&BTreeSet::new(), &mut ctx);
            assert_eq!(media.asking, BTreeSet::new());
        }

        #[tokio::test]
        async fn work_for_is_a_table_of_demand_and_state() {
            let bus = PrivateBus::start();
            let (_player, _calls) = serve(&bus).await;
            let (mut media, mut ctx) = started(&bus).await;
            let second = Some(SECOND);
            let at_rest = [
                (reading(false, None), vec![]),
                (reading(true, None), vec!["players[()](held, ())"]),
                (reading(false, second), vec!["players[()](held, ())"]),
            ];
            for (demand, expected) in at_rest {
                assert_eq!(media.work_for(&demand).described(), expected);
            }
            assert!(
                !media.playing,
                "a position with no player playing needs no clock"
            );

            media.follow(&mut ctx).await.unwrap();
            assert!(media.playing);
            let following = [
                (
                    reading(true, None),
                    vec!["players[()](held, ())", "owners", "mirror"],
                ),
                (
                    reading(true, second),
                    vec![
                        "players[()](held, ())",
                        "owners",
                        "mirror",
                        "position[()](1s, ())",
                    ],
                ),
                (
                    reading(false, Some(Duration::from_millis(250))),
                    vec![
                        "players[()](held, ())",
                        "owners",
                        "mirror",
                        "position[()](250ms, ())",
                    ],
                ),
            ];
            for (demand, expected) in following {
                assert_eq!(media.work_for(&demand).described(), expected);
            }
            media.playing = false;
            assert_eq!(
                media.work_for(&reading(true, second)).described(),
                ["players[()](held, ())", "owners", "mirror"],
                "nothing plays: the position stands still"
            );
        }
    }
}
