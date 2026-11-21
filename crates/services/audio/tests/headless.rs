//! The audio service against the private PipeWire of a headless session (docs/testing.md,
//! "Headless session"): its null sink and source, volume and mute, the sink's monitor as the
//! source, PipeWire exiting and coming back, a read of the cards on a PipeWire with no sound
//! card, and the captures (`Use`) of streams that clients link to a source. Ignored by default;
//! run it inside a session:
//!
//! ```text
//! headless -n NAME run cargo test -p atria-audio --test headless -- --ignored --nocapture
//! ```
//!
//! It refuses to run anywhere else: the socket is the session's own, never one from the
//! environment, and the PipeWire it stops carries the session's marker. The tests take the session
//! one at a time, since the first stops its PipeWire.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]
use std::path::Path;
use std::process::Command as Process;
use std::time::{Duration, SystemTime};

use atria_audio::{
    Audio, AudioConfig, AudioProfilesView, AudioState, Device, DeviceBus, DeviceId, DeviceKind,
    SetMuted, SetProfile, SetVolume, SinkChanged, SinkMuteChanged, Use, UseKind,
};
use atria_core::actor::{ActionType, Demand};
use atria_core::spawn_blocking;
use atria_e2e::{Direction, Session, Stream, Streams};
use atria_test_support::{Running, until};
use tokio::task::LocalSet;

const SINK: &str = "atria-null-sink";
const SOURCE: &str = "atria-null-source";

/// Runs the test body on a `LocalSet`, as the services thread runs actors.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

/// Sends `action` and waits for a state that passes `check`.
async fn apply(
    running: &mut Running<Audio>,
    action: impl ActionType,
    check: impl Fn(&AudioState) -> bool,
) -> AudioState {
    running.mailbox.act(action);
    until(&mut running.snapshot, |snapshot| check(snapshot))
        .await
        .value
        .as_ref()
        .clone()
}

/// The state, once it passes `check`.
async fn state_where(
    running: &mut Running<Audio>,
    check: impl Fn(&AudioState) -> bool,
) -> AudioState {
    until(&mut running.snapshot, |snapshot| check(snapshot))
        .await
        .value
        .as_ref()
        .clone()
}

fn default_sink(state: &AudioState) -> Option<&Device> {
    state.default_output()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// The session's PipeWire process, checked to carry the session's marker.
fn session_pipewire(session: &Path) -> u32 {
    let pid: u32 = std::fs::read_to_string(session.join("pipewire.pid"))
        .expect("the session's pipewire.pid")
        .trim()
        .parse()
        .unwrap();
    let environ = std::fs::read(format!("/proc/{pid}/environ")).expect("pipewire is running");
    let marker = format!("ATRIA_TEST_HEADLESS={}", session.display());
    assert!(
        environ
            .split(|&byte| byte == 0)
            .any(|variable| variable == marker.as_bytes()),
        "process {pid} isn't the session's"
    );
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    assert_eq!(name.trim(), "pipewire", "process {pid} isn't pipewire");
    pid
}

/// Starts the session's PipeWire again, as `headless start` does; this process runs inside the
/// session, so it carries the marker.
fn start_pipewire(session: &Path) {
    let script = format!(
        "setsid pipewire -c '{config}' </dev/null >>'{log}' 2>&1 & echo $! >'{pid}'",
        config = session.join("pipewire.conf").display(),
        log = session.join("log").join("pipewire.log").display(),
        pid = session.join("pipewire.pid").display(),
    );
    let status = Process::new("sh").args(["-c", &script]).status().unwrap();
    assert!(status.success());
}

/// Names `node` the default source in the session's `default` metadata, as WirePlumber writes it.
fn set_default_source(session: &Path, node: &str) {
    let status = Process::new("pw-metadata")
        .arg("-r")
        .arg(session.join("runtime").join("pipewire-0"))
        .args([
            "0",
            "default.audio.source",
            &format!(r#"{{"name":"{node}"}}"#),
            "Spa:String:JSON",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

fn threads() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("comm")).ok())
        .map(|name| name.trim().to_owned())
        .collect();
    names.sort();
    names
}

/// The run has one thread of its own, and libpipewire starts none for realtime processing.
async fn the_run_has_one_pipewire_thread() {
    for _ in 0..100 {
        let names = threads();
        if names.iter().filter(|name| *name == "pipewire").count() == 1 {
            assert!(
                names.iter().all(|name| !name.starts_with("module-rt")),
                "{names:?}"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not exactly one pipewire thread: {:?}", threads());
}

/// Names the session's sink the default source, as WirePlumber allows: it's recorded from its
/// monitor, whose volume and mute are its own. Then names the session's source again.
async fn the_sink_as_the_source(session: &Path, running: &mut Running<Audio>, sink: &Device) {
    let DeviceId::Node(sink_node) = sink.id else {
        panic!("the sink is a node: {sink:?}")
    };
    let named = session.to_owned();
    spawn_blocking(move || set_default_source(&named, SINK))
        .await
        .unwrap();
    let state = state_where(running, |state| {
        state
            .default_input()
            .is_some_and(|source| source.name == format!("{SINK}.monitor"))
    })
    .await;
    println!("the sink as the source: {:?}", state.default_input());
    let monitor = state.default_input().cloned().unwrap();
    assert_eq!(monitor.id, DeviceId::Monitor(sink_node));
    apply(
        running,
        SetVolume {
            node_id: monitor.name.clone(),
            volume: 0.3,
        },
        |state| {
            state
                .default_input()
                .is_some_and(|source| close(source.volume, 0.3))
        },
    )
    .await;
    let state = apply(
        running,
        SetMuted {
            node_id: monitor.name.clone(),
            muted: true,
        },
        |state| state.default_input().is_some_and(|source| source.muted),
    )
    .await;
    println!("after setting the monitor to 0.3 and muting it: {state:?}");
    assert!(
        default_sink(&state).is_some_and(|sink| close(sink.volume, 0.42) && !sink.muted),
        "the sink kept its own volume and mute"
    );
    let named = session.to_owned();
    spawn_blocking(move || set_default_source(&named, SOURCE))
        .await
        .unwrap();
    state_where(running, |state| {
        state
            .default_input()
            .is_some_and(|source| source.name == SOURCE)
    })
    .await;
}

/// Kills the session's PipeWire, waits for the service to see it go, starts another, and waits for
/// the service to follow.
async fn pipewire_is_killed_and_restarted(session: &Path, running: &mut Running<Audio>) {
    let pid = session_pipewire(session);
    let status = spawn_blocking(move || {
        Process::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(status.success());
    let gone = running.until_unavailable().await;
    println!("after killing PipeWire ({pid}): {gone:?}");
    // killed, it leaves its socket behind, refusing connections until a new PipeWire replaces it

    let restarted = session.to_owned();
    spawn_blocking(move || start_pipewire(&restarted))
        .await
        .unwrap();
    running.until_available().await;
    let state = state_where(running, |state| {
        default_sink(state).is_some_and(|sink| sink.name == SINK)
    })
    .await;
    println!(
        "after restarting PipeWire ({}): {state:?}",
        session_pipewire(session)
    );
}

/// The session's null nodes carry the form factor, bus and icon of a USB headset and microphone.
fn the_nodes_carry_a_kind_a_bus_and_an_icon(sink: &Device, source: &Device) {
    assert_eq!(
        (sink.kind, sink.bus, sink.icon_name.as_str()),
        (
            DeviceKind::Headphones,
            DeviceBus::Usb,
            "audio-headphones-usb"
        )
    );
    assert_eq!(
        (source.kind, source.bus, source.icon_name.as_str()),
        (
            DeviceKind::Microphone,
            DeviceBus::Usb,
            "audio-input-microphone"
        )
    );
}

#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn private_pipewire_volume_mute_and_restart() {
    local!(async {
        let held = Session::require();
        let session = held.dir().to_owned();
        let socket = held.runtime_dir().join("pipewire-0");
        println!("socket: {}", socket.display());

        let mut running = Running::<Audio>::start(AudioConfig::new(socket));
        running.until_available().await;
        running.no_event().await;

        let state = running.snapshot.borrow_and_update().value.as_ref().clone();
        println!("state at start: {state:?}");
        let sink = state.default_output().cloned().expect("a default sink");
        let source = state.default_input().cloned().expect("a default source");
        assert_eq!(
            (sink.name.as_str(), sink.description.as_str()),
            (SINK, "Null Sink")
        );
        assert_eq!(source.name, SOURCE);
        the_nodes_carry_a_kind_a_bus_and_an_icon(&sink, &source);
        the_run_has_one_pipewire_thread().await;

        let state = apply(
            &mut running,
            SetVolume {
                node_id: SINK.into(),
                volume: 0.42,
            },
            |state| default_sink(state).is_some_and(|sink| close(sink.volume, 0.42)),
        )
        .await;
        println!(
            "after setting the sink to 0.42: {:?}",
            state.default_output()
        );
        let heard = running.event::<SinkChanged>().await;
        assert!(
            close(heard.volume, 0.42) && !heard.muted,
            "a volume change is an event: {heard:?}"
        );
        running.no_event().await;

        let state = apply(
            &mut running,
            SetMuted {
                node_id: SINK.into(),
                muted: true,
            },
            |state| default_sink(state).is_some_and(|sink| sink.muted),
        )
        .await;
        println!("after muting the sink: {:?}", state.default_output());
        let heard = running.event::<SinkChanged>().await;
        assert!(heard.muted, "a mute change is an event: {heard:?}");
        assert_eq!(
            running.event::<SinkMuteChanged>().await,
            SinkMuteChanged { muted: true },
            "a mute change is a mute event"
        );
        assert!(
            default_sink(&state).is_some_and(|sink| close(sink.volume, 0.42)),
            "muting kept the volume"
        );
        apply(
            &mut running,
            SetMuted {
                node_id: SINK.into(),
                muted: false,
            },
            |state| default_sink(state).is_some_and(|sink| !sink.muted),
        )
        .await;

        let state = apply(
            &mut running,
            SetVolume {
                node_id: SOURCE.into(),
                volume: 1.25,
            },
            |state| {
                state
                    .default_input()
                    .is_some_and(|source| close(source.volume, 1.25))
            },
        )
        .await;
        println!(
            "after setting the source to 1.25: {:?}",
            state.default_input()
        );

        the_sink_as_the_source(&session, &mut running, &sink).await;

        pipewire_is_killed_and_restarted(&session, &mut running).await;
        the_run_has_one_pipewire_thread().await;

        running.shutdown().await;
    });
}

/// The session's PipeWire has a null sink and source and no sound card, so there are no profiles
/// to list or switch: this checks that wanting them and choosing one leave the service working.
#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn private_pipewire_has_no_cards_to_list() {
    local!(async {
        let session = Session::require();
        let socket = session.runtime_dir().join("pipewire-0");
        let mut running = Running::<Audio>::start(AudioConfig::new(socket));
        running.until_available().await;
        let sink = running
            .snapshot
            .borrow_and_update()
            .default_output()
            .cloned()
            .expect("a default sink");

        running
            .mailbox
            .demand(Demand::default().read(AudioProfilesView::CARDS));
        running.mailbox.act(SetProfile {
            card_id: "bluez_card.AA_BB_CC_DD_EE_FF".into(),
            profile_id: "headset-head-unit".into(),
        });
        let state = apply(
            &mut running,
            SetVolume {
                node_id: sink.name.clone(),
                volume: 0.61,
            },
            |state| default_sink(state).is_some_and(|sink| close(sink.volume, 0.61)),
        )
        .await;
        assert!(state.cards.is_empty(), "{:?}", state.cards);

        running.mailbox.demand(Demand::default());
        let state = apply(
            &mut running,
            SetVolume {
                node_id: sink.name,
                volume: 0.62,
            },
            |state| default_sink(state).is_some_and(|sink| close(sink.volume, 0.62)),
        )
        .await;
        assert!(state.cards.is_empty(), "{:?}", state.cards);
        running.shutdown().await;
    });
}

fn uses_of(state: &AudioState, kind: UseKind) -> Vec<&Use> {
    state.uses.iter().filter(|used| used.kind == kind).collect()
}

/// A recording linked to the session's microphone is a use that names the application, the device
/// and the process, and one linked to the sink's monitor is none. Returns the clients, which end
/// when they are dropped.
async fn a_microphone_is_a_use(
    streams: &Streams,
    running: &mut Running<Audio>,
    started: SystemTime,
) -> (Stream, Stream) {
    // the monitor's link first: the microphone's use shows only after it
    let made = streams.clone();
    let recorders = spawn_blocking(move || {
        let monitor = made.stream(
            Direction::Record,
            "privacy-test-monitor",
            "application.name=Monitor",
        );
        made.link(
            "atria-null-sink:monitor_FL",
            "privacy-test-monitor:input_MONO",
        );
        let recorder = made.stream(
            Direction::Record,
            "privacy-test-recorder",
            "application.name=Test_Recorder",
        );
        made.link(
            "atria-null-source:capture_MONO",
            "privacy-test-recorder:input_MONO",
        );
        (monitor, recorder)
    })
    .await
    .unwrap();
    let state = state_where(running, |state| {
        !uses_of(state, UseKind::Microphone).is_empty()
    })
    .await;
    println!("a microphone in use: {:?}", state.uses);
    assert_eq!(state.uses.len(), 1, "the monitor's recorder isn't a use");
    let used = &state.uses[0];
    assert_eq!(used.app, "Test_Recorder");
    assert_eq!(used.app_id, "test_recorder");
    assert_eq!(used.device, "Null Source");
    assert_eq!(
        used.pid,
        Some(recorders.1.pid()),
        "the client global names the process"
    );
    assert!(started <= used.started_at && used.started_at <= SystemTime::now());
    recorders
}

/// A video source with a device is a camera and one without a screen, each named for the
/// application that receives it, never for the source's own client; the uses are oldest first.
async fn a_camera_and_a_screen_are_uses(
    streams: &Streams,
    running: &mut Running<Audio>,
) -> Vec<Stream> {
    let made = streams.clone();
    let video = spawn_blocking(move || {
        let camera = made.stream(
            Direction::Playback,
            "privacy-test-camera",
            "media.class=Video/Source device.id=5 node.description=Test_Camera",
        );
        let portal = made.stream(
            Direction::Playback,
            "privacy-test-portal",
            "media.class=Video/Source application.name=xdg-desktop-portal-test",
        );
        let seen = made.stream(
            Direction::Record,
            "privacy-test-seen",
            "media.class=Stream/Input/Video application.name=Video_Call",
        );
        let shared = made.stream(
            Direction::Record,
            "privacy-test-shared",
            "media.class=Stream/Input/Video application.name=Screen_Recorder",
        );
        made.link(
            "privacy-test-camera:capture_MONO",
            "privacy-test-seen:input_MONO",
        );
        made.link(
            "privacy-test-portal:capture_MONO",
            "privacy-test-shared:input_MONO",
        );
        vec![camera, portal, seen, shared]
    })
    .await
    .unwrap();
    let state = state_where(running, |state| {
        !uses_of(state, UseKind::Camera).is_empty() && !uses_of(state, UseKind::Screen).is_empty()
    })
    .await;
    println!("after a camera and a screen: {:?}", state.uses);
    let camera = uses_of(&state, UseKind::Camera)[0];
    assert_eq!(
        (camera.app.as_str(), camera.device.as_str()),
        ("Video_Call", "Test_Camera")
    );
    let screen = uses_of(&state, UseKind::Screen)[0];
    assert_eq!(
        (screen.app.as_str(), screen.device.as_str()),
        ("Screen_Recorder", ""),
        "the receiver, not the portal"
    );
    let mut by_age = state.uses.clone();
    by_age.sort_by_key(|used| used.started_at);
    assert_eq!(by_age, state.uses, "oldest first");
    video
}

/// A real `pw-loopback` records the session's microphone into a source of its own: listed alone
/// (the microphone is open into it), and gone from the list once another client records its
/// source, which is then the one use.
#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn private_pipewire_a_loopbacks_capture_side_is_no_second_use() {
    local!(async {
        let held = Session::require();
        let streams = held.streams();
        let mut running =
            Running::<Audio>::start(AudioConfig::new(held.runtime_dir().join("pipewire-0")));
        running.until_available().await;

        let made = streams.clone();
        let relay = spawn_blocking(move || {
            let relay = made.loopback("privacy-test-relay-capture", "privacy-test-relay-source");
            made.link(
                "atria-null-source:capture_MONO",
                "privacy-test-relay-capture:input_MONO",
            );
            relay
        })
        .await
        .unwrap();
        let state = state_where(&mut running, |state| {
            !uses_of(state, UseKind::Microphone).is_empty()
        })
        .await;
        println!("the loopback alone: {:?}", state.uses);
        assert_eq!(state.uses.len(), 1, "the open microphone is listed once");

        let made = streams.clone();
        let recorder = spawn_blocking(move || {
            let recorder = made.stream(
                Direction::Record,
                "privacy-test-relay-recorder",
                "application.name=Test_Recorder",
            );
            made.link(
                "privacy-test-relay-source:capture_MONO",
                "privacy-test-relay-recorder:input_MONO",
            );
            recorder
        })
        .await
        .unwrap();
        let state = state_where(&mut running, |state| {
            state.uses.iter().any(|used| used.app == "Test_Recorder")
        })
        .await;
        println!("the loopback recorded: {:?}", state.uses);
        assert_eq!(
            state.uses.len(),
            1,
            "the recorder is the use, not the loopback"
        );
        drop(recorder);
        let state = state_where(&mut running, |state| {
            state.uses.iter().all(|used| used.app != "Test_Recorder")
        })
        .await;
        assert_eq!(state.uses.len(), 1, "the loopback is listed again");
        drop(relay);
        running.shutdown().await;
    });
}

#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn private_pipewire_captures_are_uses() {
    local!(async {
        let held = Session::require();
        let streams = held.streams();
        let started = SystemTime::now();
        let mut running =
            Running::<Audio>::start(AudioConfig::new(held.runtime_dir().join("pipewire-0")));
        running.until_available().await;
        assert!(
            running.snapshot.borrow_and_update().uses.is_empty(),
            "nothing captures at the start"
        );

        let recorders = a_microphone_is_a_use(&streams, &mut running, started).await;
        let video = a_camera_and_a_screen_are_uses(&streams, &mut running).await;

        // the link ends a use, and so does the client
        let made = streams.clone();
        spawn_blocking(move || {
            made.unlink(
                "atria-null-source:capture_MONO",
                "privacy-test-recorder:input_MONO",
            );
        })
        .await
        .unwrap();
        state_where(&mut running, |state| {
            uses_of(state, UseKind::Microphone).is_empty()
        })
        .await;
        drop(video);
        let state = state_where(&mut running, |state| state.uses.is_empty()).await;
        println!("after the clients ended: {:?}", state.uses);
        drop(recorders);
        running.shutdown().await;
    });
}
