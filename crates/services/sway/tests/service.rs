//! The sway service on the actor runtime, against a fake sway on a temporary socket: the state
//! it publishes, events, actions, bindings, and how each failure recovers.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, CompositorView, FrontOf, KeyboardLayout, MoveToWorkspace,
    SetFloating, SetFullscreen, SetKeyboardLayout, SetMinimized, WindowsOf,
};
use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf, Service};
use atria_core::definition::{Demanded, FunctionOver, Project, Service as _, Value};
use atria_sway::{Refresh, Run, Sway, SwayConfig, SwayState, SwayView, ZonesApplied};
use atria_test_support::{Properties, Running, until};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinHandle, LocalSet};
use tokio::time::{Instant, timeout};

const TREE: &[u8] = include_bytes!("fixtures/tree.json");
const WORKSPACES: &[u8] = include_bytes!("fixtures/workspaces.json");
const OUTPUTS: &[u8] = include_bytes!("fixtures/outputs.json");
const INPUTS: &[u8] = include_bytes!("fixtures/inputs.json");
const FOCUS_LEFT: &[u8] = include_bytes!("fixtures/window-focus-event.json");
const CLOSE_BEHIND: &[u8] = include_bytes!("fixtures/window-close-event.json");

/// The first backoff after a failed run.
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
/// Virtual time: a wait that should end fails fast instead of hanging.
const PATIENCE: Duration = Duration::from_secs(60);
const A_DAY: Duration = Duration::from_hours(24);

const WORKSPACE: u32 = 0;
const MODE: u32 = 2;
const WINDOW: u32 = 3;
const BINDING: u32 = 5;
const INPUT: u32 = 21;
const SHUTDOWN: u32 = 6;

/// What the fake answers, changeable while it runs.
struct Replies {
    tree: Vec<u8>,
    workspaces: Vec<u8>,
    outputs: Vec<u8>,
    binding_state: Vec<u8>,
    inputs: Vec<u8>,
    run_command: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Push {
    Event(u32, Vec<u8>),
    HangUp,
}

/// A sway that answers from fixtures and sends the events a test pushes.
struct FakeSway {
    _dir: TempDir,
    path: PathBuf,
    replies: Arc<Mutex<Replies>>,
    events: broadcast::Sender<Push>,
    commands_sender: mpsc::UnboundedSender<String>,
    commands: mpsc::UnboundedReceiver<String>,
    /// How many connections it accepted.
    connections: Arc<AtomicUsize>,
    /// How many times it was asked for the tree.
    tree_reads: Arc<AtomicUsize>,
    server: Option<JoinHandle<()>>,
}

impl FakeSway {
    /// A fake that doesn't listen yet.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sway-ipc.sock");
        let (commands_sender, commands) = mpsc::unbounded_channel();
        Self {
            _dir: dir,
            path,
            replies: Arc::new(Mutex::new(Replies {
                tree: TREE.to_vec(),
                workspaces: WORKSPACES.to_vec(),
                outputs: OUTPUTS.to_vec(),
                binding_state: br#"{"name": "default"}"#.to_vec(),
                inputs: INPUTS.to_vec(),
                run_command: br#"[{"success": true}]"#.to_vec(),
            })),
            events: broadcast::channel(256).0,
            commands_sender,
            commands,
            connections: Arc::default(),
            tree_reads: Arc::default(),
            server: None,
        }
    }

    fn listening() -> Self {
        let mut fake = Self::new();
        fake.listen();
        fake
    }

    fn listen(&mut self) {
        let listener = UnixListener::bind(&self.path).unwrap();
        let replies = Arc::clone(&self.replies);
        let events = self.events.clone();
        let commands = self.commands_sender.clone();
        let connections = Arc::clone(&self.connections);
        let tree_reads = Arc::clone(&self.tree_reads);
        self.server = Some(tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(
                    stream,
                    Arc::clone(&replies),
                    events.clone(),
                    commands.clone(),
                    Arc::clone(&tree_reads),
                ));
            }
        }));
    }

    /// As sway exits: the socket is gone, then the subscribers hear about the shutdown.
    fn exit(&mut self) {
        self.server.take().unwrap().abort();
        std::fs::remove_file(&self.path).unwrap();
        self.event(SHUTDOWN, br#"{"change": "exit"}"#);
        self.hang_up();
    }

    fn event(&self, kind: u32, payload: &[u8]) {
        self.events
            .send(Push::Event(kind | 1 << 31, payload.to_vec()))
            .unwrap();
    }

    fn binding(&self, command: &str) {
        let payload = serde_json::json!({"change": "run", "binding": {"command": command}});
        self.event(BINDING, payload.to_string().as_bytes());
    }

    /// Closes the event connections.
    fn hang_up(&self) {
        self.events.send(Push::HangUp).unwrap();
    }

    fn change(&self, change: impl FnOnce(&mut Replies)) {
        change(&mut self.replies.lock().unwrap_or_else(PoisonError::into_inner));
    }

    async fn next_command(&mut self) -> String {
        timeout(PATIENCE, self.commands.recv())
            .await
            .expect("no command arrived")
            .unwrap()
    }
}

async fn serve(
    stream: UnixStream,
    replies: Arc<Mutex<Replies>>,
    events: broadcast::Sender<Push>,
    commands: mpsc::UnboundedSender<String>,
    tree_reads: Arc<AtomicUsize>,
) {
    let (mut reader, mut writer) = stream.into_split();
    while let Some((kind, payload)) = read_message(&mut reader).await {
        let reply = {
            let replies = replies.lock().unwrap_or_else(PoisonError::into_inner);
            match kind {
                0 => {
                    commands.send(String::from_utf8(payload).unwrap()).unwrap();
                    replies.run_command.clone()
                }
                1 => replies.workspaces.clone(),
                2 => br#"{"success": true}"#.to_vec(),
                3 => replies.outputs.clone(),
                4 => {
                    tree_reads.fetch_add(1, Ordering::SeqCst);
                    replies.tree.clone()
                }
                12 => replies.binding_state.clone(),
                100 => replies.inputs.clone(),
                other => panic!("the fake doesn't know message type {other}"),
            }
        };
        if kind == 2 {
            // subscribed before the reply goes out, so no event pushed after it is lost
            let pushes = events.subscribe();
            write_message(&mut writer, kind, &reply).await;
            send_events(writer, pushes).await;
            return;
        }
        write_message(&mut writer, kind, &reply).await;
    }
}

/// Sends the events pushed. Those already waiting go out in one write, as sway's burst reaches
/// the socket.
async fn send_events(mut writer: OwnedWriteHalf, mut pushes: broadcast::Receiver<Push>) {
    while let Ok(push) = pushes.recv().await {
        let mut burst = vec![push];
        while let Ok(more) = pushes.try_recv() {
            burst.push(more);
        }
        let mut message = Vec::new();
        for push in burst {
            match push {
                Push::Event(kind, payload) => message.extend(framed(kind, &payload)),
                Push::HangUp => {
                    writer.write_all(&message).await.unwrap_or_default();
                    return;
                }
            }
        }
        // the service may have gone away, which a test checks through its availability
        writer.write_all(&message).await.unwrap_or_default();
    }
}

/// The framing, written again here so a mistake in the crate's isn't mirrored.
async fn read_message(reader: &mut OwnedReadHalf) -> Option<(u32, Vec<u8>)> {
    let mut header = [0; 14];
    reader.read_exact(&mut header).await.ok()?;
    assert_eq!(&header[..6], b"i3-ipc");
    let length = u32::from_ne_bytes(header[6..10].try_into().unwrap());
    let kind = u32::from_ne_bytes(header[10..14].try_into().unwrap());
    let mut payload = vec![0; length as usize];
    reader.read_exact(&mut payload).await.ok()?;
    Some((kind, payload))
}

fn framed(kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut message = b"i3-ipc".to_vec();
    message.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(payload);
    message
}

async fn write_message(writer: &mut OwnedWriteHalf, kind: u32, payload: &[u8]) {
    // the service may have gone away, which a test checks through its availability
    writer
        .write_all(&framed(kind, payload))
        .await
        .unwrap_or_default();
}

/// The running service, with the binding lines it sent to the runtime.
struct Started {
    running: Running<Sway>,
    bindings: mpsc::UnboundedReceiver<String>,
    /// Whether a window reads the windows, so the service has read the tree once it is available.
    reading: bool,
}

impl std::ops::Deref for Started {
    type Target = Running<Sway>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl std::ops::DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

/// What a window that shows the windows reads.
fn reading() -> DemandOf<Sway> {
    Demand::default()
        .read(CompositorView::WINDOWS)
        .read(CompositorView::WORKSPACES)
}

impl Started {
    /// Waits until the service is available, and has read the tree while a window reads it.
    async fn until_available(&mut self) {
        self.running.until_available().await;
        if self.reading {
            self.until(|state| !state.compositor.windows.is_empty())
                .await;
        }
    }

    async fn shutdown(self) {
        self.running.shutdown().await;
    }

    /// Waits until the compositor state passes `check`.
    async fn until(&mut self, check: impl Fn(&SwayState) -> bool) -> SwayState {
        let snapshot = until(&mut self.running.snapshot, |snapshot| {
            check(&snapshot.value)
        })
        .await;
        (*snapshot.value).clone()
    }

    fn state(&self) -> SwayState {
        (*self.running.snapshot.borrow().value).clone()
    }
}

/// Waits until the service is unavailable and returns the error behind it.
async fn reach_unavailable(running: &mut Started) -> String {
    match running.until_unavailable().await {
        Availability::Unavailable { detail, .. } => detail,
        other => panic!("not unavailable: {other:?}"),
    }
}

/// The registry the layouts are named through, so the tests don't depend on the machine's.
fn xkb_registry() -> Registry {
    Registry::parse(
        "<layoutList>\
         <layout><configItem><name>us</name><description>English (US)</description></configItem></layout>\
         <layout><configItem><name>de</name><description>German</description></configItem>\
         <variantList><variant><configItem><name>nodeadkeys</name><description>German (no dead keys)</description></configItem></variant></variantList></layout>\
         <layout><configItem><name>fr</name><description>French</description></configItem></layout>\
         </layoutList>",
    )
}

fn layout(id: &str, name: &str) -> KeyboardLayout {
    KeyboardLayout {
        id: id.into(),
        name: name.into(),
    }
}

/// Started with a window that reads the windows.
fn start(fake: &FakeSway) -> Started {
    let mut started = start_unread(fake);
    started.running.mailbox.demand(reading());
    started.reading = true;
    started
}

/// Started with no window reading the windows.
fn start_unread(fake: &FakeSway) -> Started {
    let (sender, bindings) = mpsc::unbounded_channel();
    let config = SwayConfig::new(Some(fake.path.clone()), move |line| {
        sender.send(line.to_owned()).unwrap();
    })
    .with_xkb_registry(xkb_registry());
    Started {
        running: Running::start(config),
        bindings,
        reading: false,
    }
}

async fn assert_no_restart(running: &mut Started) {
    assert!(
        timeout(A_DAY, running.availability.changed())
            .await
            .is_err(),
        "restarted: {:?}",
        running.availability.borrow().clone()
    );
}

fn app_ids(state: &SwayState) -> Vec<&str> {
    state
        .compositor
        .windows
        .iter()
        .map(|window| window.app_id.as_str())
        .collect()
}

fn without_behind() -> Vec<u8> {
    let mut tree: serde_json::Value = serde_json::from_slice(TREE).unwrap();
    let workspace_4 = &mut tree["nodes"][1]["nodes"][3];
    assert_eq!(workspace_4["name"], "4");
    workspace_4["nodes"]
        .as_array_mut()
        .unwrap()
        .retain(|window| window["app_id"] != "behind");
    tree.to_string().into_bytes()
}

/// Runs the test body on a `LocalSet`, as the services thread runs actors.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

#[tokio::test(start_paused = true)]
async fn the_whole_state_is_published_before_the_service_is_available() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let state = running.state();
        assert_eq!(state.sway.outputs.len(), 2);
        assert_eq!(state.compositor.workspaces.len(), 5);
        assert_eq!(
            app_ids(&state),
            [
                "right", "left", "float", "stack-a", "stack-b", "full", "behind", "tab-b", "tab-d",
                "tab-c", "tab-a", "other"
            ]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_focus_event_moves_the_window_to_the_front() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.event(WINDOW, FOCUS_LEFT);
        let state = running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .first()
                    .is_some_and(|window| window.app_id == "left")
            })
            .await;
        assert_eq!(app_ids(&state)[..3], ["left", "right", "float"]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_event_reads_the_tree_again() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.change(|replies| replies.tree = without_behind());
        fake.event(WINDOW, CLOSE_BEHIND);

        let state = running
            .until(|state| !app_ids(state).contains(&"behind"))
            .await;
        assert_eq!(state.compositor.windows.len(), 11);
        running.shutdown().await;
    });
}

/// Waits until the service has handled every event sent before: a mode change, which is handled
/// in order and reads no tree, shows up in the state.
async fn after_the_burst(fake: &FakeSway, running: &mut Started) {
    fake.change(|replies| replies.binding_state = br#"{"name": "marker"}"#.to_vec());
    fake.event(MODE, br#"{"change": "marker", "pango_markup": false}"#);
    running.until(|state| state.sway.mode == "marker").await;
}

#[tokio::test]
async fn a_burst_of_window_events_reads_the_tree_at_most_twice() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let before = fake.tree_reads.load(Ordering::SeqCst);

        for _ in 0..100 {
            fake.event(WINDOW, FOCUS_LEFT);
        }
        after_the_burst(&fake, &mut running).await;

        let reads = fake.tree_reads.load(Ordering::SeqCst) - before;
        assert!((1..=2).contains(&reads), "{reads} reads of the tree");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_flood_of_events_is_taken_in_batches_with_a_read_for_each() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let before = fake.tree_reads.load(Ordering::SeqCst);

        for _ in 0..200 {
            fake.event(WINDOW, FOCUS_LEFT);
        }
        after_the_burst(&fake, &mut running).await;

        // 64 events a batch: at least four reads, and a read for each batch, not for each event
        let reads = fake.tree_reads.load(Ordering::SeqCst) - before;
        assert!((4..=10).contains(&reads), "{reads} reads of the tree");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_window_that_retitles_itself_in_a_loop_costs_no_read_of_the_tree() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let before = fake.tree_reads.load(Ordering::SeqCst);

        // the window "right" (id 6); the fake's queue holds 256 events, so the loop paces itself
        for batch in 0..20 {
            for step in 0..100 {
                let payload = serde_json::json!({
                    "change": "title",
                    "container": {"id": 6, "name": format!("title {}", batch * 100 + step)},
                });
                fake.event(WINDOW, payload.to_string().as_bytes());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let state = running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .iter()
                    .any(|window| window.app_id == "right" && window.title == "title 1999")
            })
            .await;

        let reads = fake.tree_reads.load(Ordering::SeqCst) - before;
        assert_eq!(reads, 0, "{reads} reads of the tree");
        assert!(
            state
                .compositor
                .windows
                .iter()
                .any(|window| window.title == "left")
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_focus_or_title_change_leaves_what_the_sway_global_shows_as_it_was() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let shown = SwayView::project(&running.state(), &());

        fake.event(WINDOW, FOCUS_LEFT);
        running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .first()
                    .is_some_and(|window| window.app_id == "left")
            })
            .await;
        let payload =
            serde_json::json!({"change": "title", "container": {"id": 6, "name": "renamed"}});
        fake.event(WINDOW, payload.to_string().as_bytes());
        let state = running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .iter()
                    .any(|window| window.title == "renamed")
            })
            .await;

        assert_eq!(SwayView::project(&state, &()), shown);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_refresh_action_reads_the_layout_without_an_event() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.change(|replies| replies.tree = without_behind());
        running.mailbox.act(Refresh);

        running
            .until(|state| !app_ids(state).contains(&"behind"))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_shells_applied_zones_read_the_layout_without_an_event() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.change(|replies| replies.tree = without_behind());
        running.mailbox.act(ZonesApplied);

        running
            .until(|state| !app_ids(state).contains(&"behind"))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_raw_command_reads_the_tree_again() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        // `layout tabbed` changes the tree and sends no event
        fake.change(|replies| replies.tree = without_behind());
        running.mailbox.act(Run {
            command: "layout tabbed".into(),
        });

        assert_eq!(fake.next_command().await, "layout tabbed");
        running
            .until(|state| !app_ids(state).contains(&"behind"))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_binding_event_reads_the_tree_again() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        // a binding such as `layout tabbed` or a resize changes the tree without a window event
        fake.change(|replies| replies.tree = without_behind());
        fake.binding("layout tabbed");

        let state = running
            .until(|state| !app_ids(state).contains(&"behind"))
            .await;
        assert_eq!(state.compositor.windows.len(), 11);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_workspace_event_reads_the_workspaces_again() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        let mut workspaces: serde_json::Value = serde_json::from_slice(WORKSPACES).unwrap();
        workspaces[0]["urgent"] = true.into();
        fake.change(|replies| replies.workspaces = workspaces.to_string().into_bytes());
        fake.event(WORKSPACE, br#"{"change": "urgent"}"#);

        running
            .until(|state| state.compositor.workspaces[0].urgent)
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_mode_event_reads_the_binding_state_again() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        assert_eq!(running.state().sway.mode, "");

        fake.change(|replies| replies.binding_state = br#"{"name": "resize"}"#.to_vec());
        fake.event(MODE, br#"{"change": "resize", "pango_markup": false}"#);
        running.until(|state| state.sway.mode == "resize").await;

        fake.change(|replies| replies.binding_state = br#"{"name": "default"}"#.to_vec());
        fake.event(MODE, br#"{"change": "default", "pango_markup": false}"#);
        running.until(|state| state.sway.mode.is_empty()).await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn bindings_for_the_shell_arrive_in_order() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.binding("nop atria call a");
        fake.binding("exec foot");
        fake.binding("nop something else");
        fake.binding("nop atria call b");

        let bindings = &mut running.bindings;
        assert_eq!(bindings.recv().await.as_deref(), Some("call a"));
        assert_eq!(bindings.recv().await.as_deref(), Some("call b"));
        assert!(timeout(A_DAY, bindings.recv()).await.is_err());
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn commands_run_on_sway_and_refusals_are_only_logged() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        running.mailbox.act(Activate {
            window_id: "sway:5".into(),
        });
        running.mailbox.act(Run {
            command: "workspace 2".into(),
        });
        assert_eq!(fake.next_command().await, "[con_id=5] focus");
        assert_eq!(fake.next_command().await, "workspace 2");

        fake.change(|replies| {
            replies.run_command = br#"[{"success": false, "parse_error": true, "error": "Unknown/invalid command 'bogus'"}]"#.to_vec();
        });
        running.mailbox.act(Run {
            command: "bogus".into(),
        });
        assert_eq!(fake.next_command().await, "bogus");
        running.mailbox.act(Run {
            command: "workspace 3".into(),
        });
        assert_eq!(fake.next_command().await, "workspace 3");
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn without_a_socket_the_service_is_not_configured() {
    local!(async {
        let mut running = Running::<Sway>::start(SwayConfig::new(None, |_| {}));
        let Availability::Unavailable { reason, .. } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, atria_core::UnavailableReason::NotConfigured);
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err()
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_missing_socket_is_unavailable_until_sway_listens() {
    local!(async {
        let mut fake = FakeSway::new();
        let mut running = start(&fake);

        let reason = reach_unavailable(&mut running).await;
        assert!(
            reason.starts_with(&format!("connecting to sway at {}: ", fake.path.display())),
            "{reason}"
        );
        assert_no_restart(&mut running).await;

        fake.listen();
        running.until_available().await;
        assert_eq!(running.state().compositor.windows.len(), 12);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_socket_left_behind_is_retried_after_the_backoff() {
    local!(async {
        let mut fake = FakeSway::new();
        drop(std::os::unix::net::UnixListener::bind(&fake.path).unwrap());
        let mut running = start(&fake);

        let reason = reach_unavailable(&mut running).await;
        assert!(reason.contains("refused"), "{reason}");
        let failed = Instant::now();

        std::fs::remove_file(&fake.path).unwrap();
        fake.listen();
        running.until_available().await;
        assert_eq!(failed.elapsed(), INITIAL_BACKOFF);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_is_unavailable_until_the_socket_returns() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.exit();
        assert_eq!(
            reach_unavailable(&mut running).await,
            "sway is shutting down"
        );
        assert_no_restart(&mut running).await;

        fake.listen();
        running.until_available().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_broken_connection_is_retried_after_the_backoff() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.hang_up();
        assert_eq!(
            reach_unavailable(&mut running).await,
            "sway closed the connection"
        );
        let failed = Instant::now();
        running.until_available().await;
        assert_eq!(failed.elapsed(), INITIAL_BACKOFF);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_malformed_reply_is_retried_after_the_backoff() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        fake.change(|replies| replies.tree = b"{\"id\": ".to_vec());
        fake.event(WINDOW, FOCUS_LEFT);
        let reason = reach_unavailable(&mut running).await;
        assert!(reason.starts_with("parsing sway's get_tree: "), "{reason}");
        let failed = Instant::now();

        fake.change(|replies| replies.tree = TREE.to_vec());
        running.until_available().await;
        assert_eq!(failed.elapsed(), INITIAL_BACKOFF);
        running.shutdown().await;
    });
}

/// An Xwayland window's title is Latin-1, which sway passes on as it is.
#[tokio::test(start_paused = true)]
async fn a_title_that_is_not_utf8_keeps_the_service_available() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        let tree = String::from_utf8(TREE.to_vec())
            .unwrap()
            .replace("\"name\": \"left\"", "\"name\": \"caf\u{1}\"")
            .into_bytes()
            .into_iter()
            .flat_map(|byte| if byte == 1 { vec![0xe9] } else { vec![byte] })
            .collect();
        fake.change(|replies| replies.tree = tree);
        fake.event(WINDOW, FOCUS_LEFT);
        running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .iter()
                    .any(|window| window.title == "caf\u{fffd}")
            })
            .await;

        let mut title = br#"{"change": "title", "container": {"id": 6, "name": "caf"#.to_vec();
        title.extend_from_slice(b"\xe9\"}}");
        fake.event(WINDOW, &title);
        running
            .until(|state| {
                state
                    .compositor
                    .windows
                    .iter()
                    .any(|window| window.app_id == "right" && window.title == "caf\u{fffd}")
            })
            .await;
        assert_no_restart(&mut running).await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_command_sent_while_the_service_restarts_runs_once_it_is_back() {
    local!(async {
        let mut fake = FakeSway::new();
        let mut running = start(&fake);
        reach_unavailable(&mut running).await;

        running.mailbox.act(Run {
            command: "workspace 2".into(),
        });
        fake.listen();
        running.until_available().await;
        // it waited within the service's bound, and runs before a later one
        running.mailbox.act(Run {
            command: "workspace 3".into(),
        });
        assert_eq!(fake.next_command().await, "workspace 2");
        assert_eq!(fake.next_command().await, "workspace 3");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_of_the_shells_process_is_own() {
    local!(async {
        let fake = FakeSway::listening();
        let tree = String::from_utf8(TREE.to_vec()).unwrap().replace(
            "\"pid\": 3095505,",
            &format!("\"pid\": {},", std::process::id()),
        );
        fake.change(|replies| replies.tree = tree.into_bytes());
        let mut running = start(&fake);
        running.until_available().await;

        let own: Vec<String> = running
            .state()
            .compositor
            .windows
            .iter()
            .filter(|window| window.own)
            .map(|window| window.app_id.clone())
            .collect();
        assert_eq!(own, ["left"]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn compositor_actions_focus_by_identifier_and_activate_a_workspace_by_quoted_name() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let act = &running.mailbox;
        let workspace = |id: &str| ActivateWorkspace {
            workspace_id: id.into(),
        };

        // "left" is container 5
        act.act(Activate {
            window_id: "c3de194c0ca9be6a40c62ace795b25e4".into(),
        });
        assert_eq!(fake.next_command().await, "[con_id=5] focus");
        act.act(Activate {
            window_id: "sway:12".into(),
        });
        assert_eq!(fake.next_command().await, "[con_id=12] focus");

        act.act(Close {
            window_id: "c3de194c0ca9be6a40c62ace795b25e4".into(),
        });
        assert_eq!(fake.next_command().await, "[con_id=5] kill");

        act.act(workspace("2"));
        assert_eq!(
            fake.next_command().await,
            r#"workspace --no-auto-back-and-forth "2""#
        );
        // a quote and a semicolon stay inside the name: sway reads what is between quotes as it is
        act.act(workspace(r#"a"; exec evil"#));
        assert_eq!(
            fake.next_command().await,
            r#"workspace --no-auto-back-and-forth 'a"; exec evil'"#
        );
        // a name no quoting holds sends nothing
        act.act(workspace(r#"a"b'c; exec evil"#));

        // a window that isn't in the tree is dropped, and the next command still runs
        act.act(Activate {
            window_id: "00000000000000000000000000000000".into(),
        });
        act.act(workspace("3"));
        assert_eq!(
            fake.next_command().await,
            r#"workspace --no-auto-back-and-forth "3""#
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn compositor_actions_move_float_and_fullscreen_a_window_and_switch_the_layout() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let act = &running.mailbox;
        let left = || "c3de194c0ca9be6a40c62ace795b25e4".to_owned();

        act.act(MoveToWorkspace {
            window_id: left(),
            workspace_id: "2: web".into(),
        });
        assert_eq!(
            fake.next_command().await,
            r#"[con_id=5] move --no-auto-back-and-forth container to workspace "2: web""#
        );
        // a name no quoting holds and a window that is gone send nothing
        act.act(MoveToWorkspace {
            window_id: left(),
            workspace_id: r#"a"b'c; exec evil"#.into(),
        });
        act.act(MoveToWorkspace {
            window_id: "00000000000000000000000000000000".into(),
            workspace_id: "2".into(),
        });
        act.act(SetFloating {
            window_id: left(),
            floating: true,
        });
        assert_eq!(fake.next_command().await, "[con_id=5] floating enable");
        act.act(SetFloating {
            window_id: left(),
            floating: false,
        });
        assert_eq!(fake.next_command().await, "[con_id=5] floating disable");
        act.act(SetFullscreen {
            window_id: left(),
            fullscreen: true,
        });
        assert_eq!(fake.next_command().await, "[con_id=5] fullscreen enable");
        act.act(SetFullscreen {
            window_id: left(),
            fullscreen: false,
        });
        assert_eq!(fake.next_command().await, "[con_id=5] fullscreen disable");
        // sway has no minimize: nothing is sent, and the next command is the layout's
        act.act(SetMinimized {
            window_id: left(),
            minimized: true,
        });

        act.act(SetKeyboardLayout {
            layout_id: "us".into(),
        });
        assert_eq!(
            fake.next_command().await,
            "input type:keyboard xkb_switch_layout 0"
        );
        act.act(SetKeyboardLayout {
            layout_id: "de".into(),
        });
        assert_eq!(
            fake.next_command().await,
            "input type:keyboard xkb_switch_layout 1"
        );
        // an id that isn't a layout of the keyboard sends nothing
        act.act(SetKeyboardLayout {
            layout_id: "fr".into(),
        });
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_keyboard_layouts_are_read_at_the_start_and_again_on_an_input_event_only() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        let state = running.state().compositor;
        assert_eq!(
            state.keyboard_layouts,
            [layout("us", "English (US)"), layout("de", "German")]
        );
        assert_eq!(state.keyboard_layout, Some(1));

        // nothing is polled: the layout changed in sway, but no event says so
        fake.change(|replies| {
            let mut json: serde_json::Value = serde_json::from_slice(INPUTS).unwrap();
            json[1]["xkb_active_layout_index"] = 0.into();
            replies.inputs = serde_json::to_vec(&json).unwrap();
        });
        running.settled().await;
        assert_eq!(running.state().compositor.keyboard_layout, Some(1));

        fake.event(INPUT, br#"{"change": "xkb_layout", "input": {}}"#);
        running
            .until(|state| state.compositor.keyboard_layout == Some(0))
            .await;

        // the keyboard that has them goes away: no layouts, none active
        fake.change(|replies| replies.inputs = b"[]".to_vec());
        fake.event(INPUT, br#"{"change": "removed", "input": {}}"#);
        running
            .until(|state| {
                state.compositor.keyboard_layouts.is_empty()
                    && state.compositor.keyboard_layout.is_none()
            })
            .await;
        running.shutdown().await;
    });
}

#[test]
fn the_service_declares_both_globals_over_one_state() {
    let definition = Sway::definition();
    let names: Vec<&str> = definition
        .globals
        .iter()
        .map(|global| global.name)
        .collect();
    assert!(
        names.contains(&"Sway") && names.contains(&"Compositor"),
        "{names:?}"
    );
    assert!(
        definition
            .globals
            .iter()
            .all(|global| global.availability.is_some()),
        "both show availability"
    );
    let compositor = definition
        .globals
        .iter()
        .find(|global| global.name == "Compositor")
        .unwrap();
    assert_eq!(
        compositor.needed,
        atria_core::definition::Needed::Always,
        "the runtime needs the compositor"
    );
}

#[test]
fn the_definition_without_compositor_is_the_sway_global_alone() {
    let definition = Sway::definition().without_global("Compositor");
    let names: Vec<&str> = definition
        .globals
        .iter()
        .map(|global| global.name)
        .collect();
    assert_eq!(names, ["Sway"]);
}

#[test]
fn the_generated_files_are_the_committed_ones_and_the_compositors_is_the_shared_one() {
    let definition = Sway::definition();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    atria_core::definition::check_generated(
        &atria_core::definition::Definition::new("sway").global(
            // the Sway global alone: Compositor's file lives in its own crate
            Sway::definition().globals.remove(0),
        ),
        &dir,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let shared = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../compositor/ui/compositor.slint"),
    )
    .unwrap();
    assert_eq!(definition.globals[1].slint(), shared);
}

#[tokio::test(start_paused = true)]
async fn the_compositor_global_shows_the_sway_state_and_names_the_focused_output() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;
        let state = running.state();
        let definition = Sway::definition();
        let global = &definition.globals[1];
        let shown = Properties::of(global, Some(&state));

        assert_eq!(shown.get("has-keyboard-layout"), Some(&Value::Bool(true)));
        let Some(Value::List(windows)) = shown.get("windows") else {
            panic!("no windows");
        };
        assert_eq!(windows.len(), 12);
        assert_eq!(
            windows[0].field("id"),
            Some(&Value::from("d64c5d4e77d291d5588279320e5a5915"))
        );
        let Some(Value::List(workspaces)) = shown.get("workspaces") else {
            panic!("no workspaces");
        };
        assert_eq!(workspaces.len(), 5);
        let workspace = workspaces[0].field("id").cloned();
        let Some(Value::String(id)) = workspace else {
            panic!("no workspace id");
        };
        let front = FrontOf {
            workspace_id: id.clone(),
        };
        assert_ne!(front.answer_over(&state, &()), "");
        let of = WindowsOf {
            workspace_id: id.clone(),
        };
        let windows = of.answer_over(&state, &());
        assert_eq!(
            windows.first().map(|window| window.workspace_id.as_str()),
            Some(id.as_str())
        );
        let Some(Value::List(layouts)) = shown.get("keyboard-layouts") else {
            panic!("no keyboard layouts");
        };
        assert_eq!(layouts[1].field("id"), Some(&Value::from("de")));
        assert_eq!(
            global.focused_output(&state).as_deref(),
            Some("HEADLESS-1"),
            "the output of the focused workspace"
        );
        assert_eq!(definition.globals[0].focused_output(&state), None);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_close_on_another_workspace_leaves_the_focus_alone() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        // the seat sits on workspace 5 (focused) with nothing focused, and "right", the most
        // recent window of workspace 1, closes there
        let mut tree: serde_json::Value = serde_json::from_slice(TREE).unwrap();
        unfocus(&mut tree);
        remove_window(&mut tree, 6);
        let mut workspaces: serde_json::Value = serde_json::from_slice(WORKSPACES).unwrap();
        for workspace in workspaces.as_array_mut().unwrap() {
            workspace["focused"] = (workspace["name"] == "5").into();
        }
        fake.change(|replies| {
            replies.tree = tree.to_string().into_bytes();
            replies.workspaces = workspaces.to_string().into_bytes();
        });
        fake.event(WORKSPACE, br#"{"change": "focus"}"#);
        let payload = serde_json::json!({"change": "close", "container": {"id": 6}});
        fake.event(WINDOW, payload.to_string().as_bytes());
        running
            .until(|state| !app_ids(state).contains(&"right"))
            .await;
        let sent = timeout(A_DAY, fake.commands.recv()).await;
        assert!(sent.is_err(), "a focus command went out: {sent:?}");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_close_on_the_focused_workspace_focuses_the_next_window_when_the_focus_is_lost() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start(&fake);
        running.until_available().await;

        let mut tree: serde_json::Value = serde_json::from_slice(TREE).unwrap();
        unfocus(&mut tree);
        remove_window(&mut tree, 6);
        fake.change(|replies| replies.tree = tree.to_string().into_bytes());
        let payload = serde_json::json!({"change": "close", "container": {"id": 6}});
        fake.event(WINDOW, payload.to_string().as_bytes());
        assert_eq!(fake.next_command().await, "[con_id=5] focus");
        running.shutdown().await;
    });
}

fn focused_output(state: &SwayState) -> Option<String> {
    Sway::definition().globals[1].focused_output(state)
}

#[tokio::test(start_paused = true)]
async fn nothing_about_windows_is_read_or_published_while_no_window_reads_them() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start_unread(&fake);
        running.until_available().await;
        let before = running.state();
        assert_eq!(before.compositor.windows.len(), 0);
        assert_eq!(before.compositor.workspaces.len(), 5);
        assert!(
            before
                .compositor
                .workspaces
                .iter()
                .all(|workspace| workspace.windows.is_empty())
        );

        fake.event(WINDOW, FOCUS_LEFT);
        for change in ["new", "move", "floating", "urgent"] {
            let payload = serde_json::json!({"change": change, "container": {"id": 6}});
            fake.event(WINDOW, payload.to_string().as_bytes());
        }
        let title = serde_json::json!({"change": "title", "container": {"id": 6, "name": "x"}});
        fake.event(WINDOW, title.to_string().as_bytes());
        fake.binding("nop atria call a");
        after_the_burst(&fake, &mut running).await;

        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 0);
        let after = running.state();
        assert_eq!(after.compositor, before.compositor);
        assert_eq!(after.sway.scratchpad, before.sway.scratchpad);
        assert_eq!(running.bindings.recv().await.as_deref(), Some("call a"));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_focused_output_follows_the_workspace_events_with_no_reader() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start_unread(&fake);
        running.until_available().await;
        assert_eq!(
            focused_output(&running.state()).as_deref(),
            Some("HEADLESS-1")
        );

        let mut workspaces: serde_json::Value = serde_json::from_slice(WORKSPACES).unwrap();
        for workspace in workspaces.as_array_mut().unwrap() {
            workspace["focused"] = (workspace["name"] == "5").into();
        }
        fake.change(|replies| replies.workspaces = workspaces.to_string().into_bytes());
        fake.event(WORKSPACE, br#"{"change": "focus"}"#);
        let state = running
            .until(|state| focused_output(state).as_deref() == Some("HEADLESS-2"))
            .await;
        assert_eq!(state.compositor.windows.len(), 0);
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 0);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_reader_appearing_reads_the_tree_once_and_leaving_stops_the_following() {
    local!(async {
        let fake = FakeSway::listening();
        let mut running = start_unread(&fake);
        running.until_available().await;
        // the focus order is kept without a read
        fake.event(WINDOW, FOCUS_LEFT);
        after_the_burst(&fake, &mut running).await;
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 0);

        running.mailbox.demand(reading());
        let state = running
            .until(|state| !state.compositor.windows.is_empty())
            .await;
        assert_eq!(app_ids(&state)[..2], ["left", "right"]);
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 1);

        running.mailbox.demand(Demand::default());
        let title = serde_json::json!({"change": "title", "container": {"id": 6, "name": "x"}});
        fake.event(WINDOW, title.to_string().as_bytes());
        fake.event(WINDOW, FOCUS_LEFT);
        fake.event(WORKSPACE, br#"{"change": "focus"}"#);
        running
            .until(|state| state.compositor.windows.is_empty())
            .await;
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_close_while_unread_reads_the_tree_once_and_focuses_the_next_window() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start_unread(&fake);
        running.until_available().await;

        let mut tree: serde_json::Value = serde_json::from_slice(TREE).unwrap();
        unfocus(&mut tree);
        remove_window(&mut tree, 6);
        fake.change(|replies| replies.tree = tree.to_string().into_bytes());
        let payload = serde_json::json!({"change": "close", "container": {"id": 6}});
        fake.event(WINDOW, payload.to_string().as_bytes());
        assert_eq!(fake.next_command().await, "[con_id=5] focus");
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 1);
        assert_eq!(running.state().compositor.windows.len(), 0);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_action_on_a_window_reads_the_tree_while_no_window_reads_it() {
    local!(async {
        let mut fake = FakeSway::listening();
        let mut running = start_unread(&fake);
        running.until_available().await;

        // a workspace or layout action names no window: no tree is read for it
        running.mailbox.act(ActivateWorkspace {
            workspace_id: "2".into(),
        });
        assert_eq!(
            fake.next_command().await,
            r#"workspace --no-auto-back-and-forth "2""#
        );
        running.mailbox.act(SetKeyboardLayout {
            layout_id: "de".into(),
        });
        fake.next_command().await;
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 0);

        // "left" is container 5
        running.mailbox.act(Activate {
            window_id: "c3de194c0ca9be6a40c62ace795b25e4".into(),
        });
        assert_eq!(fake.next_command().await, "[con_id=5] focus");
        assert_eq!(fake.tree_reads.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}

fn unfocus(node: &mut serde_json::Value) {
    node["focused"] = false.into();
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node[key].as_array_mut() {
            for child in children.iter_mut() {
                unfocus(child);
            }
        }
    }
}

fn remove_window(node: &mut serde_json::Value, id: i64) {
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node[key].as_array_mut() {
            children.retain(|child| child["id"] != id);
            for child in children.iter_mut() {
                remove_window(child, id);
            }
        }
    }
}

#[test]
fn only_a_call_of_the_workspaces_windows_keeps_the_tree_followed() {
    let definition = Sway::definition();
    let mut demanded = Demanded::default();
    demanded.read(CompositorView::WORKSPACES);
    let reading = definition.demand(&demanded, &mut |_| {});
    assert!(!reading.reads(CompositorView::WINDOWS));
    assert!(reading.reads(CompositorView::WORKSPACES));
    for callback in ["windows-of", "front-of"] {
        let mut demanded = Demanded::default();
        demanded.call("Compositor", callback, vec![Value::from("1")], 1.0);
        let calling = definition.demand(&demanded, &mut |_| {});
        assert!(calling.reads(CompositorView::WINDOWS), "{callback}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_sway_ends_with_the_socket_and_fails_where_its_directory_is_gone() {
    local!(async {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("sway.sock");
        let config = SwayConfig::new(Some(socket.clone()), |_| {});
        let cause = atria_sway::Error::Shutdown;
        let wait_for = |config: &SwayConfig| {
            <Sway as Service>::retry_when(config, &cause)
                .into_wait()
                .unwrap()
        };
        let mut waiting = wait_for(&config);
        assert!(timeout(Duration::from_secs(1), &mut waiting).await.is_err());
        let _listener = UnixListener::bind(&socket).unwrap();
        timeout(PATIENCE, waiting).await.unwrap().unwrap();

        // an error, not a wait for ever: the runtime then tries again after a backoff
        let gone = SwayConfig::new(Some(dir.path().join("gone/sway.sock")), |_| {});
        let outcome = timeout(PATIENCE, wait_for(&gone)).await.unwrap();
        assert!(outcome.is_err());

        let none = SwayConfig::new(None, |_| {});
        assert!(timeout(A_DAY, wait_for(&none)).await.is_err());
    });
}
