//! The [`Audio`] service: a PipeWire thread per run, its reports published as snapshots, and the
//! volume, mute, default and profile actions passed on to it.
//!
//! **What keeps the thread running:** the service starts when a counting window reads, asks or
//! places something of `Audio`, `AudioProfiles` or `Privacy`, and the thread lives as long as the
//! run. While it runs it follows the registry, the defaults and the links, which every one of
//! the three globals shows; reading `Audio.devices` also binds every sink and source,
//! `Audio.streams` every playing and recording stream, and `AudioProfiles.cards` every sound card.
//!
//! **What holds the actor up:** an action is a send on the thread's queue, which never waits for
//! PipeWire. A state that lists a capture's process waits for one read of `/proc` per new
//! process, on the blocking pool, before it is published; a state with no new process publishes
//! at once. The start waits for the first complete state, and actions wait meanwhile.

use std::fmt;
use std::path::PathBuf;

use atria_core::actor::{Ctx, Needs, RetryWhen, Service, Surface, Work};
use tokio::sync::mpsc;

use crate::Error;
use crate::identity::Identity;
use crate::model::{Command, Request};
use crate::privacy::PrivacyView;
use crate::profiles::{AudioProfilesView, SetProfile};
use crate::socket;
use crate::state::{AudioState, DeviceId};
use crate::thread::{Report, Thread};
use crate::view::{
    AudioView, SetDefault, SetMuted, SetPort, SetVolume, SinkChanged, SinkMuteChanged,
    SourceChanged, SourceMuteChanged, default_choice, moved, node_of,
};

/// Where the service finds PipeWire, kept across restarts.
#[derive(Debug, Clone)]
pub struct AudioConfig {
    socket: Option<PathBuf>,
}

impl AudioConfig {
    /// The machine's own: the socket libpipewire's clients connect to, which is
    /// `$PIPEWIRE_REMOTE` when it's an absolute path, else `$PIPEWIRE_REMOTE` or `pipewire-0` in
    /// `$PIPEWIRE_RUNTIME_DIR` or `$XDG_RUNTIME_DIR`. Without either directory the service is
    /// unavailable, not configured. A list of remotes in `$PIPEWIRE_REMOTE` isn't supported, nor
    /// libpipewire's fallback to the system-wide `/run/pipewire`.
    ///
    /// Only that socket is used: the service connects to it itself, so `$PIPEWIRE_REMOTE` can't
    /// redirect it later.
    #[must_use]
    pub fn system() -> Self {
        Self {
            socket: socket::from_env(|name| std::env::var_os(name)),
        }
    }

    /// For PipeWire's socket at `socket`: for a shell that starts its own PipeWire and for tests,
    /// which never reach the user's.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: Some(socket.into()),
        }
    }
}

/// The audio service.
///
/// A run starts a thread for pipewire-rs, connects to PipeWire's socket, binds the `default`
/// metadata and the nodes it names as default sink and source with their devices, and publishes
/// the [`AudioState`] once two round trips and those bindings are done; then again on every
/// change.
///
/// Fails with:
///
/// - [`Error::Connect`] when the socket is missing or refuses connections, and
///   [`Error::Disconnected`] when PipeWire goes away:
///   [`Recovery::Unavailable`](atria_core::Recovery), until the socket takes connections or is
///   created again;
/// - [`Error::NotConfigured`]: [`Recovery::Unavailable`](atria_core::Recovery) for good;
/// - every other error, such as an error PipeWire reports on the connection or the thread panicking:
///   [`Recovery::Retry`](atria_core::Recovery).
///
/// An action for a node that isn't bound is ignored: only the defaults are bound, besides every
/// sink and source while a window reads `Audio.devices` and every playing and recording stream
/// while one reads `Audio.streams`. So are writes that wouldn't change what PipeWire reports.
pub struct Audio {
    thread: Thread,
    reports: mpsc::UnboundedReceiver<Report>,
    identity: Identity,
}

impl fmt::Debug for Audio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Audio").finish_non_exhaustive()
    }
}

impl Service for Audio {
    const NAME: &'static str = "audio";
    type Config = AudioConfig;
    type State = AudioState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<AudioView>()
            .action(Self::set_volume)
            .action(Self::set_muted)
            .action(Self::set_default)
            .action(Self::set_port)
            .event::<SinkChanged>()
            .event::<SourceChanged>()
            .event::<SinkMuteChanged>()
            .event::<SourceMuteChanged>();
        surface
            .global::<AudioProfilesView>()
            .action(Self::set_profile);
        surface.global::<PrivacyView>();
    }

    async fn start(config: &AudioConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let socket = config.socket.clone().ok_or(Error::NotConfigured)?;
        let (sender, mut reports) = mpsc::unbounded_channel();
        let thread = Thread::spawn(socket, sender)?;
        let mut identity = Identity::new(PathBuf::from("/proc"));
        let mut first = match reports.recv().await {
            Some(Report::State(state)) => state,
            Some(Report::Failed(error)) => return Err(error),
            None => return Err(Error::ThreadEnded),
        };
        identity.resolve(&mut first).await;
        ctx.publish(*first);
        Ok(Self {
            thread,
            reports,
            identity,
        })
    }

    /// The thread's reports, always: the defaults and the captures are the same whichever global
    /// a window reads. The devices, the streams and the cards are followed while a window reads them.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("reports", |audio| &mut audio.reports, Self::report);
        if needs.reads(AudioView::DEVICES) {
            work.hold("devices", Self::follow_devices, Self::unfollow_devices);
        }
        if needs.reads(AudioView::STREAMS) {
            work.hold("streams", Self::follow_streams, Self::unfollow_streams);
        }
        if needs.reads(AudioProfilesView::CARDS) {
            work.hold("cards", Self::follow_cards, Self::unfollow_cards);
        }
        work
    }

    /// A missing runtime directory can't be watched: the wait fails and the run starts again after
    /// a backoff.
    fn retry_when(config: &AudioConfig, _cause: &Error) -> RetryWhen {
        match config.socket.clone() {
            Some(socket) => {
                RetryWhen::from_future(async move { socket::wait_for_socket(&socket).await })
            }
            // the environment doesn't change under a running shell
            None => RetryWhen::never(),
        }
    }
}

impl Audio {
    fn set_volume(&mut self, SetVolume { node_id, volume }: SetVolume, ctx: &mut Ctx<Self>) {
        if let Some(node) = node_of(ctx.published(), &node_id) {
            self.thread
                .send(Request::Command(Command::SetVolume { node, volume }));
        }
    }

    fn set_muted(&mut self, SetMuted { node_id, muted }: SetMuted, ctx: &mut Ctx<Self>) {
        if let Some(node) = node_of(ctx.published(), &node_id) {
            self.thread
                .send(Request::Command(Command::SetMuted { node, muted }));
        }
    }

    fn set_default(&mut self, SetDefault { device_id }: SetDefault, ctx: &mut Ctx<Self>) {
        if let Some((direction, name)) = default_choice(ctx.published(), &device_id) {
            self.thread.send(Request::Command(Command::SetDefault {
                direction,
                name: name.to_owned(),
            }));
        }
    }

    fn set_port(&mut self, SetPort { device_id, port_id }: SetPort, ctx: &mut Ctx<Self>) {
        if let Some(DeviceId::Node(node)) = node_of(ctx.published(), &device_id) {
            self.thread.send(Request::Command(Command::SetPort {
                node,
                port: port_id,
            }));
        }
    }

    fn set_profile(&mut self, action: SetProfile) {
        self.thread.send(Request::Command(Command::SetProfile {
            card: action.card_id,
            profile: action.profile_id,
        }));
    }

    /// A window reads the devices: every sink and source is bound from now on, so each is known.
    fn follow_devices(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Devices(true));
    }

    /// No window reads the devices any more, or the run ends.
    fn unfollow_devices(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Devices(false));
    }

    /// A window reads the streams: every playing and every recording stream is bound from now on.
    fn follow_streams(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Streams(true));
    }

    /// No window reads the streams any more, or the run ends.
    fn unfollow_streams(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Streams(false));
    }

    /// A window reads the cards: every sound card's profiles are read and followed from now on.
    fn follow_cards(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Profiles(true));
    }

    /// No window reads the cards any more, or the run ends.
    fn unfollow_cards(&mut self, _ctx: &mut Ctx<Self>) {
        self.thread.send(Request::Profiles(false));
    }

    /// A state the thread completed, or its failure. The events a change of the defaults' volume
    /// or mute brings follow the state that shows it.
    async fn report(&mut self, report: Report, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let mut state = match report {
            Report::State(state) => state,
            Report::Failed(error) => return Err(error),
        };
        self.identity.resolve(&mut state).await;
        let (sink, source) = moved(ctx.published(), &state);
        ctx.publish(*state);
        if let Some(sink) = sink {
            ctx.emit(SinkChanged {
                volume: sink.volume,
                muted: sink.muted,
            });
            if sink.mute_changed {
                ctx.emit(SinkMuteChanged { muted: sink.muted });
            }
        }
        if let Some(source) = source {
            ctx.emit(SourceChanged {
                volume: source.volume,
                muted: source.muted,
            });
            if source.mute_changed {
                ctx.emit(SourceMuteChanged {
                    muted: source.muted,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::time::Duration;

    use atria_core::actor::{ActionType as _, Demand, Needs};
    use atria_core::definition::{Demanded, Service as _, check_generated};
    use pipewire::loop_::Timeout;
    use pipewire::main_loop::MainLoopRc;

    use super::*;
    use crate::state::{Device, DeviceBus, DeviceId, DeviceKind, Direction, NodeId};

    /// An actor on `thread`, and the sender of its reports.
    fn actor(thread: Thread) -> (Audio, mpsc::UnboundedSender<Report>) {
        let (reports, inbox) = mpsc::unbounded_channel();
        let audio = Audio {
            thread,
            reports: inbox,
            identity: Identity::new(PathBuf::from("/nonexistent")),
        };
        (audio, reports)
    }

    /// An actor whose thread nobody listens to.
    fn quiet() -> Audio {
        actor(Thread::recording().0).0
    }

    /// Runs `test` with an actor whose thread is a queue, and a function that tells what it was
    /// asked since the last call.
    fn with_thread(test: impl FnOnce(Audio, &dyn Fn() -> Vec<String>)) {
        pipewire::init();
        let main_loop = MainLoopRc::new(None).unwrap();
        let (thread, receiver) = Thread::recording();
        let queue = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&queue);
        let _attached = receiver.attach(main_loop.loop_(), move |request| {
            record.borrow_mut().push(format!("{request:?}"));
        });
        let asked = || {
            main_loop.loop_().iterate(Timeout::Finite(Duration::ZERO));
            queue.take()
        };
        test(actor(thread).0, &asked);
    }

    fn device(id: u32, name: &str, direction: Direction, volume: f32, muted: bool) -> Device {
        Device {
            id: DeviceId::Node(NodeId(id)),
            name: name.into(),
            direction,
            description: name.into(),
            profile: String::new(),
            default: true,
            unplugged: false,
            has_state: true,
            volume,
            muted,
            kind: DeviceKind::Speaker,
            bus: DeviceBus::Pci,
            icon_name: String::new(),
            ports: Vec::new(),
        }
    }

    fn state(volume: f32, muted: bool) -> AudioState {
        AudioState {
            devices: vec![
                device(40, "sink", Direction::Output, volume, muted),
                Device {
                    id: DeviceId::Monitor(NodeId(41)),
                    ..device(41, "source.monitor", Direction::Input, 0.3, false)
                },
            ],
            ..AudioState::default()
        }
    }

    fn reading(devices: bool, streams: bool, cards: bool) -> Needs<Audio> {
        let mut needs = Needs::default();
        if devices {
            needs = needs.read(AudioView::DEVICES);
        }
        if streams {
            needs = needs.read(AudioView::STREAMS);
        }
        if cards {
            needs = needs.read(AudioProfilesView::CARDS);
        }
        needs
    }

    #[test]
    fn the_generated_files_are_the_committed_ones() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Audio::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn what_the_windows_read_is_the_services_demand() {
        let definition = Audio::definition();
        let mut demanded = Demanded::default();
        demanded.read(AudioView::STREAMS);
        let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(demand.reads(AudioView::STREAMS) && !demand.reads(AudioView::DEVICES));
        let mut demanded = Demanded::default();
        demanded.read(AudioView::DEVICES);
        let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(demand.reads(AudioView::DEVICES) && !demand.reads(AudioView::STREAMS));
        assert!(!demand.reads(AudioProfilesView::CARDS));
        let mut demanded = Demanded::default();
        demanded.read(AudioProfilesView::CARDS);
        let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(demand.reads(AudioProfilesView::CARDS));
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default(),
            "the defaults and the captures need no read"
        );
    }

    #[test]
    fn work_is_a_table_of_needs() {
        let audio = quiet();
        for (needs, expected) in [
            (reading(false, false, false), vec!["reports"]),
            (
                reading(true, false, false),
                vec!["reports", "devices[()](held, ())"],
            ),
            (
                reading(false, true, false),
                vec!["reports", "streams[()](held, ())"],
            ),
            (
                reading(false, false, true),
                vec!["reports", "cards[()](held, ())"],
            ),
            (
                reading(true, true, true),
                vec![
                    "reports",
                    "devices[()](held, ())",
                    "streams[()](held, ())",
                    "cards[()](held, ())",
                ],
            ),
        ] {
            assert_eq!(audio.work(&needs).described(), expected);
        }
    }

    #[test]
    fn what_a_window_reads_is_asked_of_the_thread_and_given_up_again() {
        with_thread(|mut audio, asked| {
            let mut ctx = Ctx::detached();
            audio.follow_devices(&mut ctx);
            audio.follow_streams(&mut ctx);
            audio.follow_cards(&mut ctx);
            audio.unfollow_devices(&mut ctx);
            audio.unfollow_streams(&mut ctx);
            audio.unfollow_cards(&mut ctx);
            assert_eq!(
                asked(),
                [
                    "Devices(true)",
                    "Streams(true)",
                    "Profiles(true)",
                    "Devices(false)",
                    "Streams(false)",
                    "Profiles(false)"
                ]
            );
        });
    }

    #[test]
    fn a_volume_or_mute_goes_to_the_node_the_id_names() {
        with_thread(|mut audio, asked| {
            let mut ctx = Ctx::detached();
            ctx.publish(state(0.5, false));
            audio.set_volume(
                SetVolume {
                    node_id: "sink".into(),
                    volume: 0.75,
                },
                &mut ctx,
            );
            audio.set_muted(
                SetMuted {
                    node_id: "source.monitor".into(),
                    muted: true,
                },
                &mut ctx,
            );
            audio.set_volume(
                SetVolume {
                    node_id: "gone".into(),
                    volume: 0.5,
                },
                &mut ctx,
            );
            assert_eq!(
                asked(),
                [
                    "Command(SetVolume { node: Node(NodeId(40)), volume: 0.75 })",
                    "Command(SetMuted { node: Monitor(NodeId(41)), muted: true })",
                ]
            );
        });
    }

    #[test]
    fn nothing_is_named_before_the_first_state() {
        with_thread(|mut audio, asked| {
            let mut ctx = Ctx::detached();
            audio.set_muted(
                SetMuted {
                    node_id: "sink".into(),
                    muted: true,
                },
                &mut ctx,
            );
            assert_eq!(asked(), Vec::<String>::new());
        });
    }

    #[test]
    fn a_default_and_a_profile_go_by_name() {
        with_thread(|mut audio, asked| {
            let mut ctx = Ctx::detached();
            ctx.publish(state(0.5, false));
            audio.set_default(
                SetDefault {
                    device_id: "sink".into(),
                },
                &mut ctx,
            );
            audio.set_default(
                SetDefault {
                    device_id: "source.monitor".into(),
                },
                &mut ctx,
            );
            audio.set_profile(SetProfile {
                card_id: "bluez_card.AA".into(),
                profile_id: "headset".into(),
            });
            assert_eq!(
                asked(),
                [
                    "Command(SetDefault { direction: Output, name: \"sink\" })",
                    "Command(SetProfile { card: \"bluez_card.AA\", profile: \"headset\" })",
                ],
                "a monitor is no default to choose"
            );
        });
    }

    #[test]
    fn a_newer_value_for_a_node_replaces_one_that_waits() {
        let volume = |node: &str, volume| SetVolume {
            node_id: node.into(),
            volume,
        };
        assert!(volume("a", 0.5).replaces(&volume("a", 0.4)));
        assert!(!volume("a", 0.5).replaces(&volume("b", 0.4)));
        let muted = |node: &str, muted| SetMuted {
            node_id: node.into(),
            muted,
        };
        assert!(muted("a", true).replaces(&muted("a", false)));
        assert!(!muted("a", true).replaces(&muted("b", false)));
    }

    #[tokio::test]
    async fn a_state_is_published_and_a_change_of_a_default_is_an_event() {
        let mut audio = quiet();
        let mut ctx = Ctx::detached();
        ctx.publish(state(0.5, false));

        audio
            .report(Report::State(Box::new(state(0.6, false))), &mut ctx)
            .await
            .unwrap();
        assert_eq!(*ctx.published(), state(0.6, false));
        assert_eq!(
            ctx.emitted::<SinkChanged>().collect::<Vec<_>>(),
            [&SinkChanged {
                volume: 0.6,
                muted: false
            }]
        );
        assert_eq!(
            ctx.emitted::<SinkMuteChanged>().count(),
            0,
            "the mute is the same"
        );

        audio
            .report(Report::State(Box::new(state(0.6, true))), &mut ctx)
            .await
            .unwrap();
        assert_eq!(
            ctx.emitted::<SinkMuteChanged>().collect::<Vec<_>>(),
            [&SinkMuteChanged { muted: true }]
        );
        assert_eq!(ctx.emitted::<SourceChanged>().count(), 0);
    }

    #[tokio::test]
    async fn a_failure_of_the_thread_ends_the_run() {
        let mut audio = quiet();
        let mut ctx = Ctx::detached();
        let failed = audio
            .report(Report::Failed(Error::Disconnected), &mut ctx)
            .await;
        assert_matches!(failed, Err(Error::Disconnected));
    }

    #[tokio::test]
    async fn the_reports_are_a_stream_the_actor_follows() {
        let (mut audio, reports) = actor(Thread::recording().0);
        reports
            .send(Report::State(Box::new(state(0.5, false))))
            .unwrap();
        let polled = std::future::poll_fn(|cx| audio.reports.poll_recv(cx)).await;
        assert_matches!(polled, Some(Report::State(_)));
    }
}
