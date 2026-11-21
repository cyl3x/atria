//! The media service on the actor runtime, against fake MPRIS players on a private `dbus-daemon`:
//! the players followed only while a window reads them, appearing and leaving, the changes they
//! announce, `Seeked`, the active player, each action reaching the player, the quirks of real
//! players, a player that doesn't answer, covers, and the bus going away and coming back.
//!
//! The fakes answer calls from a raw message loop rather than zbus interfaces, so a player can
//! leave properties out or send them with the types real players get wrong.
//!
//! Real time: the bus is another process, and a paused clock would race it. Each test runs on a
//! `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_media::{
    Backends, Capabilities, LoopStatus, Media, MediaState, MediaView, Next, PlaybackStatus, Player,
    PlayerName, PositionOf, Previous, Raise, Seek, SeekOffset, SetLoopStatus, SetPosition,
    SetShuffle, SetStatus, SetVolume, Track, TrackId,
};
use atria_test_support::{PrivateBus, until};
use futures_core::Stream;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::message::Type;
use zbus::{Connection, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const MPV: &str = "org.mpris.MediaPlayer2.mpv";
const FIREFOX: &str = "org.mpris.MediaPlayer2.firefox.instance_1_23";
const SPOTIFY: &str = "org.mpris.MediaPlayer2.spotify";
/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long something that shouldn't happen is waited for.
const QUIET: Duration = Duration::from_millis(300);
const SECOND: Duration = Duration::from_secs(1);

type Props = HashMap<String, OwnedVariant>;

fn props(entries: Vec<(&str, Variant<'_>)>) -> Props {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_owned(), OwnedVariant::try_from(value).unwrap()))
        .collect()
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap()
}

fn object_path(path: &str) -> Variant<'static> {
    Variant::from(ObjectPath::try_from(path.to_owned()).unwrap())
}

fn metadata(entries: Vec<(&str, Variant<'static>)>) -> Variant<'static> {
    let entries: HashMap<String, Variant<'static>> = entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    Variant::from(entries)
}

/// A track as the specification has players send it.
fn song(id: &str, title: &str) -> Variant<'static> {
    song_with_art(id, title, "file:///tmp/cover.png")
}

/// [`song`] with the cover at `art`.
fn song_with_art(id: &str, title: &str, art: &str) -> Variant<'static> {
    metadata(vec![
        ("mpris:trackid", object_path(id)),
        ("mpris:length", Variant::from(micros(200 * SECOND))),
        ("mpris:artUrl", Variant::from(art.to_owned())),
        ("xesam:title", Variant::from(title.to_owned())),
        ("xesam:artist", Variant::from(vec!["Artist", "Guest"])),
        ("xesam:album", Variant::from("Album")),
        ("xesam:url", Variant::from("file:///music/song.flac")),
    ])
}

fn root(identity: &str, desktop_entry: &str) -> Props {
    props(vec![
        ("Identity", Variant::from(identity.to_owned())),
        ("DesktopEntry", Variant::from(desktop_entry.to_owned())),
        ("CanRaise", Variant::from(true)),
        ("CanQuit", Variant::from(true)),
    ])
}

/// A player interface with every property, at `position` in [`song`] `id`.
fn playback(status: &str, id: &str, title: &str, position: Duration) -> Props {
    props(vec![
        ("PlaybackStatus", Variant::from(status.to_owned())),
        ("LoopStatus", Variant::from("None")),
        ("Shuffle", Variant::from(false)),
        ("Volume", Variant::from(0.8)),
        ("Rate", Variant::from(1.0)),
        ("MinimumRate", Variant::from(1.0)),
        ("MaximumRate", Variant::from(1.0)),
        ("CanControl", Variant::from(true)),
        ("CanPlay", Variant::from(true)),
        ("CanPause", Variant::from(true)),
        ("CanGoNext", Variant::from(true)),
        ("CanGoPrevious", Variant::from(false)),
        ("CanSeek", Variant::from(true)),
        ("Position", Variant::from(micros(position))),
        ("Metadata", song(id, title)),
    ])
}

/// A player's interfaces, as the fake serves them.
#[derive(Debug, Default)]
struct Model {
    root: Props,
    player: Props,
    /// The properties set since the last `PropertiesChanged` of their interface.
    root_changed: Vec<String>,
    player_changed: Vec<String>,
}

/// An MPRIS player on the private bus.
struct FakePlayer {
    connection: Connection,
    model: Arc<Mutex<Model>>,
    calls: mpsc::UnboundedReceiver<String>,
}

impl FakePlayer {
    /// Serves `root` and `player`, then takes the bus name `name`.
    async fn start(bus: &PrivateBus, name: &str, root: Props, player: Props) -> Self {
        let connection = connect(bus).await;
        let (sender, calls) = mpsc::unbounded_channel();
        let model = Arc::new(Mutex::new(Model {
            root,
            player,
            ..Model::default()
        }));
        // before the name, so no call is lost
        let stream = MessageStream::from(&connection);
        tokio::spawn(serve(
            connection.clone(),
            Arc::clone(&model),
            sender,
            stream,
        ));
        connection.request_name(name).await.unwrap();
        Self {
            connection,
            model,
            calls,
        }
    }

    /// A player that takes `name` and never answers a call; the receiver gets each call's member.
    async fn hung(bus: &PrivateBus, name: &str) -> (Connection, mpsc::UnboundedReceiver<String>) {
        let connection = connect(bus).await;
        let (sender, calls) = mpsc::unbounded_channel();
        let mut stream = MessageStream::from(&connection);
        tokio::spawn(async move {
            while let Some(Ok(message)) = next(&mut stream).await {
                if message.message_type() == Type::MethodCall {
                    let member = message.header().member().map(ToString::to_string);
                    sender.send(member.unwrap_or_default()).unwrap_or_default();
                }
            }
        });
        connection.request_name(name).await.unwrap();
        (connection, calls)
    }

    /// Changes a property of the player interface, without a signal.
    fn set(&self, name: &str, value: Variant<'_>) {
        let mut model = self.model.lock().unwrap();
        model
            .player
            .insert(name.into(), OwnedVariant::try_from(value).unwrap());
        model.player_changed.push(name.to_owned());
    }

    /// Changes a property of the player interface, without a signal and without making the next
    /// `PropertiesChanged` carry it: what a player does that moves without saying so.
    fn set_quietly(&self, name: &str, value: Variant<'_>) {
        let mut model = self.model.lock().unwrap();
        model
            .player
            .insert(name.into(), OwnedVariant::try_from(value).unwrap());
    }

    /// Changes a property of the root interface, without a signal.
    fn set_root(&self, name: &str, value: Variant<'_>) {
        let mut model = self.model.lock().unwrap();
        model
            .root
            .insert(name.into(), OwnedVariant::try_from(value).unwrap());
        model.root_changed.push(name.to_owned());
    }

    /// `PropertiesChanged` for `interface`, with the values set since the last one, as players
    /// send it.
    async fn changed(&self, interface: &str) {
        let values: HashMap<String, OwnedVariant> = {
            let mut guard = self.model.lock().unwrap();
            let model = &mut *guard;
            let (names, properties) = if interface == ROOT {
                (&mut model.root_changed, &model.root)
            } else {
                (&mut model.player_changed, &model.player)
            };
            let values = names
                .iter()
                .filter_map(|name| Some((name.clone(), properties.get(name)?.clone())))
                .collect();
            names.clear();
            values
        };
        self.connection
            .emit_signal(
                None::<&str>,
                PATH,
                PROPERTIES,
                "PropertiesChanged",
                &(interface, values, Vec::<&str>::new()),
            )
            .await
            .unwrap();
    }

    /// Sets the playback status and says so.
    async fn status(&self, status: &str) {
        self.set("PlaybackStatus", Variant::from(status.to_owned()));
        self.changed(PLAYER).await;
    }

    /// Jumps to `position` and says so, with `Seeked`.
    async fn seek(&self, position: Duration) {
        self.set("Position", Variant::from(micros(position)));
        self.connection
            .emit_signal(None::<&str>, PATH, PLAYER, "Seeked", &(micros(position),))
            .await
            .unwrap();
    }

    async fn next_call(&mut self) -> String {
        timeout(PATIENCE, self.calls.recv())
            .await
            .expect("no call came")
            .unwrap()
    }

    async fn assert_no_call(&mut self) {
        if let Ok(Some(call)) = timeout(QUIET, self.calls.recv()).await {
            panic!("an unexpected call: {call}");
        }
    }

    /// Leaves the bus, as a player does when it quits.
    async fn stop(self) {
        self.connection.close().await.unwrap();
    }
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

/// Answers calls from the model; records each call but the reads, as `Method` or
/// `Method arguments`.
async fn serve(
    connection: Connection,
    model: Arc<Mutex<Model>>,
    calls: mpsc::UnboundedSender<String>,
    mut stream: MessageStream,
) {
    while let Some(Ok(message)) = next(&mut stream).await {
        if message.message_type() != Type::MethodCall {
            continue;
        }
        let header = message.header();
        let interface = header
            .interface()
            .map(ToString::to_string)
            .unwrap_or_default();
        let member = header.member().map(ToString::to_string).unwrap_or_default();
        let body = message.body();
        let record = |call: String| calls.send(call).unwrap_or_default();
        let replied = match (interface.as_str(), member.as_str()) {
            (PROPERTIES, "GetAll") => {
                let (wanted,): (String,) = body.deserialize().unwrap();
                let properties = {
                    let model = model.lock().unwrap();
                    match wanted.as_str() {
                        ROOT => model.root.clone(),
                        PLAYER => model.player.clone(),
                        _ => Props::new(),
                    }
                };
                connection.reply(&header, &properties).await
            }
            (PROPERTIES, "Get") => {
                let (_interface, name): (String, String) = body.deserialize().unwrap();
                let value = model.lock().unwrap().player.get(&name).cloned();
                match value {
                    Some(value) => connection.reply(&header, &(value,)).await,
                    None => {
                        connection
                            .reply_error(
                                &header,
                                "org.freedesktop.DBus.Error.InvalidArgs",
                                &("no such property",),
                            )
                            .await
                    }
                }
            }
            (PROPERTIES, "Set") => {
                let (_interface, name, value): (String, String, OwnedVariant) =
                    body.deserialize().unwrap();
                let shown = match &*value {
                    Variant::F64(value) => value.to_string(),
                    Variant::Bool(value) => value.to_string(),
                    Variant::Str(value) => value.as_str().to_owned(),
                    other => format!("{other:?}"),
                };
                record(format!("Set {name} {shown}"));
                connection.reply(&header, &()).await
            }
            (PLAYER, "SetPosition") => {
                let (track, position): (OwnedObjectPath, i64) = body.deserialize().unwrap();
                record(format!("SetPosition {} {position}", track.as_str()));
                connection.reply(&header, &()).await
            }
            (PLAYER, "Seek") => {
                let (offset,): (i64,) = body.deserialize().unwrap();
                record(format!("Seek {offset}"));
                connection.reply(&header, &()).await
            }
            (PLAYER | ROOT, method) => {
                record(method.to_owned());
                connection.reply(&header, &()).await
            }
            _ => {
                connection
                    .reply_error(
                        &header,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        &("no such method",),
                    )
                    .await
            }
        };
        // the caller may be gone by now
        replied.unwrap_or_default();
    }
}

type Running = atria_test_support::Running<Media>;

async fn connect(bus: &PrivateBus) -> Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .build()
        .await
        .unwrap()
}

fn backends(bus: &PrivateBus) -> Backends {
    Backends {
        session_bus: bus.address.clone(),
        proc: unsandboxed_proc(),
    }
}

/// A `/proc` in which this process, which the fake players run in, is in no sandbox.
fn unsandboxed_proc() -> PathBuf {
    let proc = Path::new(env!("CARGO_TARGET_TMPDIR")).join("proc");
    fs::create_dir_all(proc.join(std::process::id().to_string()).join("root")).unwrap();
    proc
}

fn start(bus: &PrivateBus) -> Running {
    Running::start(backends(bus))
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// The state the service published last.
fn latest(running: &Running) -> MediaState {
    (*running.snapshot.borrow().value).clone()
}

fn availability(running: &Running) -> Availability {
    running.availability.borrow().clone()
}

/// What a window that shows the players does: reads them, and the position at `position`.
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

/// Has a window read the players, once the service is up and has followed them.
async fn follow(running: &mut Running) {
    running.mailbox.demand(reading(true, None));
    running.reach(&Availability::Available).await;
    running.settled().await;
}

/// What a config's callbacks ask.
enum Action {
    SetStatus(PlaybackStatus),
    Next,
    Previous,
    SetPosition {
        track: Option<TrackId>,
        position: Duration,
    },
    SeekForward(Duration),
    SeekBackward(Duration),
    SetVolume(f64),
    SetLoop(LoopStatus),
    SetShuffle(bool),
    Raise,
}

fn send(running: &Running, player: &str, action: Action) {
    let player_id = player.to_owned();
    let mailbox = &running.mailbox;
    let millis = |by: Duration| by.as_secs_f64() * 1000.0;
    match action {
        Action::SetStatus(status) => mailbox.act(SetStatus { player_id, status }),
        Action::Next => mailbox.act(Next { player_id }),
        Action::Previous => mailbox.act(Previous { player_id }),
        Action::SetPosition { track, position } => mailbox.act(SetPosition {
            player_id,
            track_id: track.map(|track| track.0).unwrap_or_default(),
            position,
        }),
        Action::SeekForward(by) => mailbox.act(Seek {
            player_id,
            offset: SeekOffset(millis(by)),
        }),
        Action::SeekBackward(by) => mailbox.act(Seek {
            player_id,
            offset: SeekOffset(-millis(by)),
        }),
        Action::SetVolume(volume) => mailbox.act(SetVolume { player_id, volume }),
        Action::SetLoop(status) => mailbox.act(SetLoopStatus {
            player_id,
            loop_status: status,
        }),
        Action::SetShuffle(shuffle) => mailbox.act(SetShuffle { player_id, shuffle }),
        Action::Raise => mailbox.act(Raise { player_id }),
    }
}

fn names(state: &MediaState) -> Vec<&str> {
    state
        .players
        .iter()
        .map(|player| player.name.0.as_str())
        .collect()
}

fn active(state: &MediaState) -> Option<&str> {
    state.active().map(|player| player.name.0.as_str())
}

fn player<'a>(state: &'a MediaState, name: &str) -> Option<&'a Player> {
    state.players.iter().find(|player| player.name.0 == name)
}

fn elapsed(state: &MediaState, name: &str) -> Option<Duration> {
    player(state, name)?
        .position
        .map(|position| position.elapsed)
}

fn status_of(state: &MediaState, name: &str) -> Option<PlaybackStatus> {
    player(state, name).map(|player| player.status)
}

#[tokio::test]
async fn players_on_the_bus_at_the_start_are_in_the_first_state() {
    local(async {
        let bus = PrivateBus::start();
        let mut mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let _firefox = FakePlayer::start(
            &bus,
            FIREFOX,
            root("Mozilla Firefox", "firefox"),
            playback(
                "Paused",
                "/org/mpris/MediaPlayer2/firefox",
                "A video",
                3 * SECOND,
            ),
        )
        .await;
        let mut running = start(&bus);

        follow(&mut running).await;
        let state = latest(&running);
        assert_eq!(names(&state), [MPV, FIREFOX]);
        let first = state.active().unwrap();
        assert_eq!(
            Player {
                position: None,
                ..first.clone()
            },
            Player {
                name: PlayerName(MPV.into()),
                app: "mpv".into(),
                identity: "mpv".into(),
                desktop_entry: "mpv".into(),
                status: PlaybackStatus::Playing,
                loop_status: Some(LoopStatus::Off),
                shuffle: Some(false),
                volume: Some(0.8),
                rate: 1.0,
                can: Capabilities {
                    control: true,
                    play: true,
                    pause: true,
                    next: true,
                    previous: false,
                    seek: true,
                    raise: true,
                },
                track: Track {
                    id: Some(TrackId("/org/mpv/track/1".into())),
                    title: "First".into(),
                    artists: vec!["Artist".into(), "Guest".into()],
                    album: "Album".into(),
                    length: Some(200 * SECOND),
                    art_url: "file:///tmp/cover.png".into(),
                    art_file: "/tmp/cover.png".into(),
                    url: "file:///music/song.flac".into(),
                },
                position: None,
                art: None,
            }
        );
        assert_eq!(elapsed(&state, MPV), Some(10 * SECOND));
        let firefox = player(&state, FIREFOX).unwrap();
        assert_eq!(firefox.app, "firefox");
        assert_eq!(firefox.identity, "Mozilla Firefox");
        assert_eq!(firefox.status, PlaybackStatus::Paused);
        // reading calls nothing
        mpv.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_player_appears_and_leaves() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        follow(&mut running).await;
        assert_eq!(latest(&running), MediaState::default());

        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let state = until(&mut running.snapshot, |state| !state.players.is_empty()).await;
        assert_eq!(names(&state), [MPV]);
        assert_eq!(state.players[0].identity, "mpv");
        assert_eq!(state.players[0].track.title, "First");

        mpv.stop().await;
        until(&mut running.snapshot, |state| state.players.is_empty()).await;
        assert_eq!(availability(&running), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn announced_changes_are_read_again() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 150 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        // the next track, announced with the metadata alone, as players do: where it is has to be
        // asked
        mpv.set("Metadata", song("/org/mpv/track/2", "Second"));
        mpv.set_quietly("Position", Variant::from(0_i64));
        mpv.changed(PLAYER).await;
        let state = until(&mut running.snapshot, |state| {
            state.players[0].track.title == "Second" && elapsed(state, MPV) == Some(Duration::ZERO)
        })
        .await;
        assert_eq!(
            state.players[0].track.id,
            Some(TrackId("/org/mpv/track/2".into()))
        );

        mpv.set_root("Identity", Variant::from("mpv media player"));
        mpv.changed(ROOT).await;
        until(&mut running.snapshot, |state| {
            state.players[0].identity == "mpv media player"
        })
        .await;

        // a change no signal announces isn't seen: nothing polls
        mpv.set("Volume", Variant::from(0.1));
        tokio::time::sleep(QUIET).await;
        assert_eq!(latest(&running).players[0].volume, Some(0.8));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn seeked_reads_the_position_again() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        assert_eq!(elapsed(&latest(&running), MPV), Some(10 * SECOND));

        mpv.seek(95 * SECOND).await;
        until(&mut running.snapshot, |state| {
            elapsed(state, MPV) == Some(95 * SECOND)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_active_player_is_the_one_that_played_last() {
    local(async {
        const A: &str = "org.mpris.MediaPlayer2.a";
        const B: &str = "org.mpris.MediaPlayer2.b";
        const C: &str = "org.mpris.MediaPlayer2.c";
        let bus = PrivateBus::start();
        let a = FakePlayer::start(
            &bus,
            A,
            root("A", "a"),
            playback("Playing", "/a/1", "A", SECOND),
        )
        .await;
        let b = FakePlayer::start(
            &bus,
            B,
            root("B", "b"),
            playback("Paused", "/b/1", "B", SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        assert_eq!(names(&latest(&running)), [A, B]);
        assert_eq!(active(&latest(&running)), Some(A));

        // both play: the one that started last
        b.status("Playing").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, B) == Some(PlaybackStatus::Playing)
        })
        .await;
        assert_eq!(names(&state), [B, A]);
        assert_eq!(active(&state), Some(B));

        // a playing one before one that stopped
        b.status("Paused").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, B) == Some(PlaybackStatus::Paused)
        })
        .await;
        assert_eq!(names(&state), [A, B]);
        assert_eq!(active(&state), Some(A));

        // neither plays: the one that stopped last
        a.status("Stopped").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, A) == Some(PlaybackStatus::Stopped)
        })
        .await;
        assert_eq!(names(&state), [A, B]);
        assert_eq!(active(&state), Some(B), "paused counts, stopped doesn't");
        b.status("Playing").await;
        until(&mut running.snapshot, |state| {
            status_of(state, B) == Some(PlaybackStatus::Playing)
        })
        .await;
        b.status("Paused").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, B) == Some(PlaybackStatus::Paused)
        })
        .await;
        assert_eq!(names(&state), [B, A]);
        assert_eq!(active(&state), Some(B));

        // one never seen playing comes last, and the others stay listed
        let c = FakePlayer::start(
            &bus,
            C,
            root("C", "c"),
            playback("Paused", "/c/1", "C", SECOND),
        )
        .await;
        let state = until(&mut running.snapshot, |state| state.players.len() == 3).await;
        assert_eq!(names(&state), [B, A, C]);
        assert_eq!(active(&state), Some(B));

        // nothing plays or is paused: no active player
        b.status("Stopped").await;
        until(&mut running.snapshot, |state| {
            status_of(state, B) == Some(PlaybackStatus::Stopped)
        })
        .await;
        c.status("Stopped").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, "org.mpris.MediaPlayer2.c") == Some(PlaybackStatus::Stopped)
        })
        .await;
        assert_eq!(active(&state), None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn playerctlds_mirror_is_no_player() {
    local(async {
        const MIRROR: &str = "org.mpris.MediaPlayer2.playerctld";
        let bus = PrivateBus::start();
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let _mirror = FakePlayer::start(
            &bus,
            MIRROR,
            root("playerctld", "playerctld"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        let state = latest(&running);
        assert_eq!(names(&state), [MPV], "the mirror is never listed");
        assert_eq!(active(&state), Some(MPV));
        running.shutdown().await;
    })
    .await;
}

/// The position stands where it was when it differs by less than half of the quiet time waited.
///
/// It is computed from the wall clock at each publish, and a position read that was asked for
/// when a player was followed or played answers after the position was taken, with a publish of
/// its own: that moves it by the answer's latency, a few milliseconds. A position that moved with
/// time would differ by the whole of [`QUIET`].
#[track_caller]
fn stands(now: Duration, before: Duration) {
    let moved = now.abs_diff(before);
    assert!(moved < QUIET / 2, "the position moved by {moved:?}");
}

#[tokio::test]
async fn the_position_moves_while_it_is_read_and_a_player_plays() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        let first = until(&mut running.snapshot, |state| !state.players.is_empty()).await;
        assert!(first.position >= 10 * SECOND);

        // the players are read, the position isn't: it stands
        tokio::time::sleep(QUIET).await;
        stands(latest(&running).position, first.position);

        running
            .mailbox
            .demand(reading(true, Some(Duration::from_millis(50))));
        until(&mut running.snapshot, |state| {
            state.position >= first.position + Duration::from_millis(150)
        })
        .await;

        // nothing plays: it stands still where playback had got to
        mpv.status("Paused").await;
        until(&mut running.snapshot, |state| {
            status_of(state, MPV) == Some(PlaybackStatus::Paused)
        })
        .await;
        let still = latest(&running).position;
        tokio::time::sleep(QUIET).await;
        stands(latest(&running).position, still);

        // it plays again and nothing reads the position: still nothing
        mpv.status("Playing").await;
        until(&mut running.snapshot, |state| state.position > still).await;
        running.mailbox.demand(reading(true, None));
        running.settled().await;
        let gone = latest(&running).position;
        tokio::time::sleep(QUIET).await;
        stands(latest(&running).position, gone);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn commands_reach_the_player() {
    local(async {
        let bus = PrivateBus::start();
        let mut mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        let track = Some(TrackId("/org/mpv/track/1".into()));
        let expected = [
            (Action::SetStatus(PlaybackStatus::Paused), "Pause"),
            (Action::SetStatus(PlaybackStatus::Stopped), "Stop"),
            (Action::Next, "Next"),
            (Action::Previous, "Previous"),
            (
                Action::SetPosition {
                    track,
                    position: 30 * SECOND,
                },
                "SetPosition /org/mpv/track/1 30000000",
            ),
            (Action::SeekForward(5 * SECOND), "Seek 5000000"),
            (Action::SeekBackward(5 * SECOND), "Seek -5000000"),
            (Action::SetVolume(0.5), "Set Volume 0.5"),
            (
                Action::SetLoop(LoopStatus::Playlist),
                "Set LoopStatus Playlist",
            ),
            (Action::SetLoop(LoopStatus::Off), "Set LoopStatus None"),
            (Action::SetShuffle(true), "Set Shuffle true"),
            (Action::Raise, "Raise"),
        ];
        for (action, call) in expected {
            send(&running, MPV, action);
            assert_eq!(mpv.next_call().await, call);
        }

        // another track's position, and a player that isn't there
        send(
            &running,
            MPV,
            Action::SetPosition {
                track: Some(TrackId("/org/mpv/track/9".into())),
                position: 30 * SECOND,
            },
        );
        send(
            &running,
            "org.mpris.MediaPlayer2.nobody",
            Action::SetStatus(PlaybackStatus::Paused),
        );

        mpv.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_playback_status_the_player_has_sends_nothing() {
    local(async {
        let bus = PrivateBus::start();
        let mut mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        send(&running, MPV, Action::SetStatus(PlaybackStatus::Playing));
        mpv.assert_no_call().await;
        send(&running, MPV, Action::SetStatus(PlaybackStatus::Paused));
        assert_eq!(mpv.next_call().await, "Pause");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_action_that_can_move_the_player_reads_its_position_again() {
    local(async {
        let bus = PrivateBus::start();
        let mut mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        // a player that moves without saying so
        mpv.set("Position", Variant::from(micros(42 * SECOND)));
        send(&running, MPV, Action::SetStatus(PlaybackStatus::Playing));
        assert_eq!(mpv.next_call().await, "Play");
        until(&mut running.snapshot, |state| {
            elapsed(state, MPV) == Some(42 * SECOND)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_quirks_of_real_players_take_defaults() {
    local(async {
        let bus = PrivateBus::start();
        // Spotify's types, and no Position, Volume, LoopStatus, Shuffle, or Rate
        let mut spotify = FakePlayer::start(
            &bus,
            SPOTIFY,
            props(vec![("Identity", Variant::from("Spotify"))]),
            props(vec![
                ("PlaybackStatus", Variant::from("Paused")),
                ("CanControl", Variant::from(true)),
                ("CanSeek", Variant::from(true)),
                (
                    "Metadata",
                    metadata(vec![
                        ("mpris:trackid", Variant::from("spotify:track:abc")),
                        ("mpris:length", Variant::from(200_000_000_u64)),
                        ("xesam:title", Variant::from("Song")),
                        ("xesam:artist", Variant::from("Solo")),
                        ("xesam:album", Variant::from(7_i32)),
                    ]),
                ),
            ]),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        let state = latest(&running);
        let read = player(&state, SPOTIFY).unwrap();
        assert_eq!(read.app, "spotify");
        assert_eq!(read.desktop_entry, "");
        assert_eq!(read.track.id, Some(TrackId("spotify:track:abc".into())));
        assert_eq!(read.track.length, Some(200 * SECOND));
        assert_eq!(read.track.artists, ["Solo"]);
        assert_eq!(read.track.album, "");
        assert_eq!(
            (read.position, read.volume, read.loop_status, read.shuffle),
            (None, None, None, None)
        );
        assert!((read.rate - 1.0).abs() < f64::EPSILON);
        assert!(read.can.control && read.can.seek && !read.can.play && !read.can.raise);

        // a string track id can't go into SetPosition, and without a position there's no seeking by
        // the distance either
        let to_30 = || Action::SetPosition {
            track: Some(TrackId("spotify:track:abc".into())),
            position: 30 * SECOND,
        };
        send(&running, SPOTIFY, to_30());
        spotify.assert_no_call().await;

        spotify.set("Position", Variant::from(micros(10 * SECOND)));
        spotify.changed(PLAYER).await;
        until(&mut running.snapshot, |state| {
            elapsed(state, SPOTIFY) == Some(10 * SECOND)
        })
        .await;
        send(&running, SPOTIFY, to_30());
        assert_eq!(spotify.next_call().await, "Seek 20000000");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_player_that_doesnt_answer_holds_up_no_other() {
    local(async {
        const HUNG: &str = "org.mpris.MediaPlayer2.hung";
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        follow(&mut running).await;

        let (_hung, mut hung_calls) = FakePlayer::hung(&bus, HUNG).await;
        let read = timeout(PATIENCE, hung_calls.recv()).await.unwrap();
        assert_eq!(read.as_deref(), Some("GetAll"));
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", SECOND),
        )
        .await;
        // well within the 5 s the hung one gets
        let state = timeout(
            Duration::from_secs(3),
            until(&mut running.snapshot, |state| !state.players.is_empty()),
        )
        .await
        .expect("held up by the player that doesn't answer");
        assert_eq!(names(&state), [MPV]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_bus_going_away_and_coming_back() {
    local(async {
        let mut bus = PrivateBus::start();
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        assert_eq!(names(&latest(&running)), [MPV]);

        bus.stop();
        running.until_unavailable().await;
        bus.restart();
        follow(&mut running).await;
        // a fresh run: the player went with the old bus
        until(&mut running.snapshot, |state| state.players.is_empty()).await;

        let _back = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/2", "Second", SECOND),
        )
        .await;
        let state = until(&mut running.snapshot, |state| {
            names(state) == [MPV] && state.players[0].track.title == "Second"
        })
        .await;
        assert_eq!(state.players[0].status, PlaybackStatus::Playing);
        running.shutdown().await;
    })
    .await;
}

/// Counts the `Get` and `GetAll` calls made on the bus: a monitor sees every call, in the bus's
/// order.
struct Monitor {
    stream: MessageStream,
    _connection: Connection,
}

impl Monitor {
    async fn start(address: &str) -> Self {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(
                    vec![
                        "type='method_call',member='GetAll'",
                        "type='method_call',member='Get'",
                    ],
                    0_u32,
                ),
            )
            .await
            .unwrap();
        Self {
            stream: MessageStream::from(&connection),
            _connection: connection,
        }
    }

    /// The `GetAll` calls since the last count.
    async fn get_alls(&mut self, probe: &Connection) -> usize {
        let calls = self.calls(probe).await;
        calls.iter().filter(|member| *member == "GetAll").count()
    }

    /// The members of the `Get` and `GetAll` calls since the last count. A `GetAll` to the bus
    /// itself, sent from `probe` after them, comes after them in the monitor too, so waiting for
    /// it waits for all of them.
    async fn calls(&mut self, probe: &Connection) -> Vec<String> {
        probe
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some(PROPERTIES),
                "GetAll",
                &("org.atria.Marker",),
            )
            .await
            // the bus has no such interface, and says so: the call is only a marker
            .unwrap_err();
        let mut seen = Vec::new();
        timeout(PATIENCE, async {
            loop {
                let message = next(&mut self.stream).await.unwrap().unwrap();
                let for_the_bus = message
                    .header()
                    .destination()
                    .is_some_and(|destination| destination.as_str() == "org.freedesktop.DBus");
                if for_the_bus {
                    return;
                }
                // the bus's own signals and replies to the monitor reach it too
                if message.message_type() != Type::MethodCall {
                    continue;
                }
                let member = message.header().member().map(ToString::to_string);
                seen.push(member.unwrap_or_default());
            }
        })
        .await
        .expect("the monitor saw the marker");
        seen
    }
}

#[tokio::test]
async fn a_players_change_reaches_the_state_without_a_get_all() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut monitor = Monitor::start(&bus.address).await;
        let mut running = start(&bus);
        follow(&mut running).await;
        // the root and the player interface, once each
        assert_eq!(monitor.get_alls(&mpv.connection).await, 2);

        mpv.set("Volume", Variant::from(0.3));
        mpv.status("Paused").await;
        until(&mut running.snapshot, |state| {
            status_of(state, MPV) == Some(PlaybackStatus::Paused)
                && state.players[0].volume == Some(0.3)
        })
        .await;
        mpv.set_root("Identity", Variant::from("mpv again"));
        mpv.changed(ROOT).await;
        until(&mut running.snapshot, |state| {
            state.players[0].identity == "mpv again"
        })
        .await;
        mpv.set("Metadata", song("/org/mpv/track/2", "Second"));
        mpv.changed(PLAYER).await;
        until(&mut running.snapshot, |state| {
            state.players[0].track.title == "Second"
        })
        .await;
        assert_eq!(monitor.get_alls(&mpv.connection).await, 0);
        running.shutdown().await;
    })
    .await;
}

/// A `/proc` in which this process, which the fake players run in, is or isn't in a sandbox.
fn proc_with_sandbox(dir: &tempfile::TempDir, sandboxed: bool) -> PathBuf {
    let proc = dir.path().join("proc");
    let root = proc.join(std::process::id().to_string()).join("root");
    fs::create_dir_all(&root).unwrap();
    if sandboxed {
        fs::write(root.join(".flatpak-info"), "[Application]\n").unwrap();
    }
    proc
}

#[tokio::test]
async fn a_sandboxed_player_has_no_file_art_and_another_keeps_it() {
    local(async {
        let art = |sandboxed: bool| async move {
            let bus = PrivateBus::start();
            let dir = tempfile::TempDir::new().unwrap();
            let _player = FakePlayer::start(
                &bus,
                MPV,
                root("mpv", "mpv"),
                playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
            )
            .await;
            let mut running = Running::start(Backends {
                proc: proc_with_sandbox(&dir, sandboxed),
                ..backends(&bus)
            });
            running.mailbox.demand(reading(true, None));
            let state = until(&mut running.snapshot, |state| !state.players.is_empty()).await;
            running.shutdown().await;
            let track = &state.players[0].track;
            (track.art_url.clone(), track.art_file.clone())
        };
        assert_eq!(art(true).await, (String::new(), String::new()));
        assert_eq!(
            art(false).await,
            (
                "file:///tmp/cover.png".to_owned(),
                "/tmp/cover.png".to_owned()
            )
        );
    })
    .await;
}

#[tokio::test]
async fn a_player_that_cannot_be_looked_at_has_no_art_file() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let _player = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        // a `/proc` without the player's process in it
        let mut running = Running::start(Backends {
            proc: dir.path().join("empty-proc"),
            ..backends(&bus)
        });
        running.mailbox.demand(reading(true, None));
        let state = until(&mut running.snapshot, |state| !state.players.is_empty()).await;
        running.shutdown().await;
        assert_eq!(state.players[0].track.art_file, "");
    })
    .await;
}

/// A byte array a player has no business sending: the service never keeps it.
fn junk() -> Variant<'static> {
    Variant::from(vec![7_u8; 100 * 1024])
}

#[tokio::test]
async fn properties_and_metadata_the_service_doesnt_read_are_dropped_before_they_are_stored() {
    local(async {
        let bus = PrivateBus::start();
        let mut player = playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND);
        player.insert("Junk".into(), OwnedVariant::try_from(junk()).unwrap());
        let with_junk = |title: &str| {
            metadata(vec![
                ("mpris:trackid", object_path("/org/mpv/track/1")),
                ("xesam:title", Variant::from(title.to_owned())),
                ("xesam:albumArtData", junk()),
            ])
        };
        player.insert(
            "Metadata".into(),
            OwnedVariant::try_from(with_junk("First")).unwrap(),
        );
        let mpv = FakePlayer::start(&bus, MPV, root("mpv", "mpv"), player).await;
        let mut running = start(&bus);
        follow(&mut running).await;
        until(&mut running.snapshot, |state| {
            state
                .players
                .first()
                .is_some_and(|player| player.track.title == "First")
        })
        .await;

        mpv.set("Junk", junk());
        mpv.set("Metadata", with_junk("Second"));
        mpv.changed(PLAYER).await;
        let state = until(&mut running.snapshot, |state| {
            state.players[0].track.title == "Second"
        })
        .await;
        assert_eq!(
            state.players[0].track.id,
            Some(TrackId("/org/mpv/track/1".into()))
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_player_name_that_leaves_keeps_the_other_names_of_its_connection_followed() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        mpv.connection.request_name(SPOTIFY).await.unwrap();
        let mut running = start(&bus);
        follow(&mut running).await;
        until(&mut running.snapshot, |state| state.players.len() == 2).await;

        mpv.connection.release_name(MPV).await.unwrap();
        until(&mut running.snapshot, |state| names(state) == [SPOTIFY]).await;
        mpv.set("Volume", Variant::from(0.3));
        mpv.changed(PLAYER).await;
        until(&mut running.snapshot, |state| {
            player(state, SPOTIFY).is_some_and(|player| player.volume == Some(0.3))
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_action_that_cannot_move_the_player_costs_no_read() {
    local(async {
        let bus = PrivateBus::start();
        let mut mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut monitor = Monitor::start(&bus.address).await;
        let mut running = start(&bus);
        follow(&mut running).await;
        assert_eq!(monitor.calls(&mpv.connection).await, ["GetAll", "GetAll"]);

        send(&running, MPV, Action::SetVolume(0.5));
        send(&running, MPV, Action::SetLoop(LoopStatus::Track));
        send(&running, MPV, Action::SetShuffle(true));
        for call in ["Set Volume 0.5", "Set LoopStatus Track", "Set Shuffle true"] {
            assert_eq!(mpv.next_call().await, call);
        }
        send(&running, MPV, Action::Raise);
        assert_eq!(mpv.next_call().await, "Raise");
        send(&running, MPV, Action::SetStatus(PlaybackStatus::Paused));
        assert_eq!(mpv.next_call().await, "Pause");
        // the one action that can move the player is the one that asks where it is
        let mut asked = Vec::new();
        while asked.is_empty() {
            tokio::time::sleep(QUIET).await;
            asked = monitor.calls(&mpv.connection).await;
        }
        tokio::time::sleep(QUIET).await;
        asked.extend(monitor.calls(&mpv.connection).await);
        assert_eq!(asked, ["Get"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn players_are_followed_only_while_a_window_reads_them() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut monitor = Monitor::start(&bus.address).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        running.settled().await;
        assert_eq!(latest(&running), MediaState::default());
        assert_eq!(monitor.calls(&mpv.connection).await, Vec::<String>::new());

        running.mailbox.demand(reading(true, None));
        until(&mut running.snapshot, |state| state.players.len() == 1).await;
        assert_eq!(monitor.get_alls(&mpv.connection).await, 2);

        // nothing reads them any more: they are let go, and nothing they do is read
        running.mailbox.demand(reading(false, None));
        until(&mut running.snapshot, |state| state.players.is_empty()).await;
        mpv.set("Volume", Variant::from(0.3));
        mpv.status("Paused").await;
        mpv.seek(50 * SECOND).await;
        running.settled().await;
        assert_eq!(latest(&running), MediaState::default());
        assert_eq!(monitor.calls(&mpv.connection).await, Vec::<String>::new());

        // the window comes back and the players are read anew
        running.mailbox.demand(reading(true, None));
        let state = until(&mut running.snapshot, |state| state.players.len() == 1).await;
        assert_eq!(status_of(&state, MPV), Some(PlaybackStatus::Paused));
        assert_eq!(state.players[0].volume, Some(0.3));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_names_of_one_connection_each_get_their_position_and_jumps() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        mpv.connection.request_name(SPOTIFY).await.unwrap();
        let mut running = start(&bus);
        follow(&mut running).await;
        let state = until(&mut running.snapshot, |state| state.players.len() == 2).await;
        assert_eq!(elapsed(&state, MPV), Some(10 * SECOND));
        assert_eq!(elapsed(&state, SPOTIFY), Some(10 * SECOND));

        mpv.seek(95 * SECOND).await;
        until(&mut running.snapshot, |state| {
            elapsed(state, MPV) == Some(95 * SECOND) && elapsed(state, SPOTIFY) == Some(95 * SECOND)
        })
        .await;

        // one start for the connection: its names stay in the order they appeared
        mpv.status("Playing").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, SPOTIFY) == Some(PlaybackStatus::Playing)
        })
        .await;
        assert_eq!(names(&state), [MPV, SPOTIFY]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_name_that_joins_a_followed_connection_starts_from_where_its_player_is() {
    local(async {
        let bus = PrivateBus::start();
        let mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;
        until(&mut running.snapshot, |state| state.players.len() == 1).await;
        mpv.seek(95 * SECOND).await;
        until(&mut running.snapshot, |state| {
            elapsed(state, MPV) == Some(95 * SECOND)
        })
        .await;

        // the mirror holds the 10 s it read first: the new name takes the jump
        mpv.connection.request_name(SPOTIFY).await.unwrap();
        let state = until(&mut running.snapshot, |state| state.players.len() == 2).await;
        assert_eq!(elapsed(&state, SPOTIFY), Some(95 * SECOND));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_connection_that_owns_many_player_names_lists_four_and_another_still_shows() {
    local(async {
        let bus = PrivateBus::start();
        let greedy = FakePlayer::start(
            &bus,
            "org.mpris.MediaPlayer2.greedy00",
            root("greedy", "greedy"),
            playback("Paused", "/org/greedy/1", "First", 10 * SECOND),
        )
        .await;
        for index in 1..40 {
            greedy
                .connection
                .request_name(format!("org.mpris.MediaPlayer2.greedy{index:02}"))
                .await
                .unwrap();
        }
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Paused", "/org/mpv/track/1", "Second", 10 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        follow(&mut running).await;

        let state = until(&mut running.snapshot, |state| {
            player(state, MPV).is_some() && state.players.len() == 5
        })
        .await;
        assert_eq!(
            names(&state)
                .iter()
                .filter(|name| name.contains("greedy"))
                .count(),
            4
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn positions_read_at_the_start_are_stamped_from_before_a_player_that_does_not_answer() {
    local(async {
        const HUNG: &str = "org.mpris.MediaPlayer2.hung";
        let bus = PrivateBus::start();
        let (_hung, _calls) = FakePlayer::hung(&bus, HUNG).await;
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 60 * SECOND),
        )
        .await;
        let before = atria_media::Timestamp::now();
        let mut running = start(&bus);
        // the first state waits for the player that doesn't answer, 5 s at most
        follow(&mut running).await;
        let state = until(&mut running.snapshot, |state| !state.players.is_empty()).await;
        assert_eq!(names(&state), [MPV]);
        let read_at = state.players[0].position.unwrap().read_at;
        assert!(
            read_at.0.saturating_sub(before.0) < SECOND,
            "stamped {:?} after the start",
            read_at.0.saturating_sub(before.0)
        );
        running.shutdown().await;
    })
    .await;
}

/// A picture of `width` by `height` pixels in `dir`, as the `file://` URL a player names it by.
fn cover(dir: &tempfile::TempDir, name: &str, width: u32, height: u32) -> String {
    let file = dir.path().join(name);
    image::RgbaImage::from_pixel(width, height, image::Rgba([200, 10, 10, 255]))
        .save(&file)
        .unwrap();
    format!("file://{}", file.display())
}

#[tokio::test]
async fn a_cover_is_decoded_once_per_file_and_follows_the_track() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let big = cover(&dir, "big.png", 1000, 500);
        let small = cover(&dir, "small.png", 8, 4);
        let mut first = playback("Paused", "/org/mpv/track/1", "First", 10 * SECOND);
        first.insert(
            "Metadata".into(),
            OwnedVariant::try_from(song_with_art("/org/mpv/track/1", "First", &big)).unwrap(),
        );
        let mpv = FakePlayer::start(&bus, MPV, root("mpv", "mpv"), first).await;
        let mut running = start(&bus);
        follow(&mut running).await;

        // shrunk to 512 pixels on the longer side
        let state = until(&mut running.snapshot, |state| {
            state
                .players
                .first()
                .is_some_and(|player| player.art.is_some())
        })
        .await;
        let art = state.players[0].art.clone().unwrap();
        assert_eq!((art.width(), art.height()), (512, 256));

        // another change leaves the decoded pixels as they are
        mpv.status("Playing").await;
        let state = until(&mut running.snapshot, |state| {
            status_of(state, MPV) == Some(PlaybackStatus::Playing)
        })
        .await;
        let kept = state.players[0].art.clone().unwrap();
        assert!(std::ptr::eq(art.rgba().as_ptr(), kept.rgba().as_ptr()));

        // the next track has another cover, and then one that isn't a picture
        mpv.set(
            "Metadata",
            song_with_art("/org/mpv/track/2", "Second", &small),
        );
        mpv.changed(PLAYER).await;
        let state = until(&mut running.snapshot, |state| {
            state.players[0]
                .art
                .as_ref()
                .is_some_and(|art| art.width() == 8)
        })
        .await;
        assert_eq!(state.players[0].track.title, "Second");
        let missing = "file:///nonexistent/cover.png";
        mpv.set(
            "Metadata",
            song_with_art("/org/mpv/track/3", "Third", missing),
        );
        mpv.changed(PLAYER).await;
        let state = until(&mut running.snapshot, |state| {
            state.players[0].track.title == "Third"
        })
        .await;
        assert!(state.players[0].art.is_none());
        running.shutdown().await;
    })
    .await;
}

#[test]
fn what_the_windows_read_is_the_services_demand() {
    use atria_core::definition::{Demanded, Service as _, Value};

    let definition = Media::definition();
    let mut demanded = Demanded::default();
    demanded.read(MediaView::ACTIVE);
    demanded.read(MediaView::POSITION);
    let plain = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert!(plain.reads(MediaView::ACTIVE));
    assert!(!plain.reads(MediaView::PLAYERS));
    assert_eq!(plain.rate(MediaView::POSITION), Some(SECOND));
    demanded.call("Media", "position-every", vec![Value::Number(250.0)], 1.0);
    let quick = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert_eq!(
        quick.rate(MediaView::POSITION),
        Some(Duration::from_millis(250))
    );
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}

fn asking(ids: &[&str]) -> DemandOf<Media> {
    ids.iter().fold(Demand::default(), |demand, id| {
        demand.query(PositionOf {
            player_id: (*id).into(),
        })
    })
}

fn position_of(player: &str) -> PositionOf {
    PositionOf {
        player_id: player.into(),
    }
}

#[tokio::test]
async fn a_players_position_is_answered_once_a_second_while_it_is_asked() {
    local(async {
        const A: &str = "org.mpris.MediaPlayer2.a";
        let bus = PrivateBus::start();
        let _mpv = FakePlayer::start(
            &bus,
            MPV,
            root("mpv", "mpv"),
            playback("Playing", "/org/mpv/track/1", "First", 10 * SECOND),
        )
        .await;
        let _stopped = FakePlayer::start(
            &bus,
            A,
            root("a", "a"),
            playback("Stopped", "/a/1", "A", 20 * SECOND),
        )
        .await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        running
            .mailbox
            .demand(asking(&[MPV, A, "org.mpris.MediaPlayer2.nobody"]));

        let first = until(&mut running.snapshot, |snapshot| {
            snapshot
                .answer_of(&position_of(MPV))
                .copied()
                .is_some_and(|position| position >= 10 * SECOND)
        })
        .await;
        let at = first.answer_of(&position_of(MPV)).copied().unwrap();
        // it moves on with the clock
        let later = until(&mut running.snapshot, |snapshot| {
            snapshot
                .answer_of(&position_of(MPV))
                .copied()
                .is_some_and(|position| position >= at + SECOND)
        })
        .await;
        assert_eq!(
            later.answer_of(&position_of(A)).copied(),
            Some(Duration::ZERO)
        );
        assert_eq!(
            later
                .answer_of(&position_of("org.mpris.MediaPlayer2.nobody"))
                .copied(),
            Some(Duration::ZERO)
        );

        // nothing asks any more: the answers go and nothing ticks
        running.mailbox.demand(reading(true, None));
        let ended = until(&mut running.snapshot, |snapshot| {
            snapshot.answers.is_empty()
        })
        .await;
        assert_eq!(ended.players.len(), 2);
        running.settled().await;
        tokio::time::sleep(Duration::from_millis(2300)).await;
        assert!(!running.snapshot.has_changed().unwrap());
        running.shutdown().await;
    })
    .await;
}
