//! The Hyprland service on the actor runtime, against a fake Hyprland on two temporary sockets:
//! the state it publishes, the events that make it read again, its actions in both dispatch
//! languages, the bindings, and how each failure recovers.
//!
//! The fixtures are derived from the JSON writers of Hyprland's source, not recorded (see
//! `src/project.rs`, which says how). The fake follows the connection model read from the source
//! of 0.57.2: one request per connection on `.socket.sock`, answered and closed, and a stream of
//! lines on `.socket2.sock`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_compositor as compositor;
use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, CompositorState, KeyboardLayout, MoveToWorkspace,
    SetFloating, SetFullscreen, SetKeyboardLayout, SetMinimized,
};
use atria_core::actor::{Demand, DemandOf, Service};
use atria_core::definition::{Demanded, FunctionOver, Service as _, Value};
use atria_core::{Availability, UnavailableReason};
use atria_hyprland::{
    Dispatch, Hyprland, HyprlandConfig, HyprlandLanguage, HyprlandView, MoveToSpecial, Refresh,
    Run, SetSpecialShown, Sockets,
};
use atria_test_support::{Properties, Running, until};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinHandle, LocalSet};
use tokio::time::timeout;

/// Virtual time: a wait that should end fails fast instead of hanging.
const PATIENCE: Duration = Duration::from_secs(60);
const A_DAY: Duration = Duration::from_hours(24);

/// Runs the test body on a `LocalSet`, as the services thread runs actors.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

#[derive(Debug, Clone)]
enum Push {
    /// Lines written to every event connection in one write.
    Lines(Vec<String>),
    HangUp,
}

/// The replies of a Hyprland version's fixtures.
fn fixtures(version: &str) -> HashMap<String, Vec<u8>> {
    let read = |name: &str| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(version)
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    };
    let mut replies = HashMap::from([
        ("j/version".to_owned(), read("version.json")),
        ("j/clients".to_owned(), read("clients.json")),
        ("j/workspaces".to_owned(), read("workspaces.json")),
        ("j/monitors".to_owned(), read("monitors.json")),
        ("j/activewindow".to_owned(), read("activewindow.json")),
        ("j/devices".to_owned(), read("devices.json")),
        ("submap".to_owned(), b"default\n".to_vec()),
        ("dispatch".to_owned(), b"ok".to_vec()),
    ]);
    if version == "0.55" {
        replies.insert("j/status".to_owned(), read("status-hyprlang.json"));
    }
    replies
}

/// A Hyprland that answers from fixtures and sends the event lines a test pushes.
struct FakeHyprland {
    _dir: TempDir,
    sockets: Sockets,
    replies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Every request received, in order.
    log: Arc<Mutex<Vec<String>>>,
    events: broadcast::Sender<Push>,
    dispatch_sender: mpsc::UnboundedSender<String>,
    dispatches: mpsc::UnboundedReceiver<String>,
    request_connections: Arc<AtomicUsize>,
    event_connections: Arc<AtomicUsize>,
    servers: Vec<JoinHandle<()>>,
}

impl FakeHyprland {
    /// A fake that doesn't listen yet.
    fn new(version: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let (dispatch_sender, dispatches) = mpsc::unbounded_channel();
        Self {
            sockets: Sockets::in_dir(dir.path()),
            _dir: dir,
            replies: Arc::new(Mutex::new(fixtures(version))),
            log: Arc::default(),
            events: broadcast::channel(64).0,
            dispatch_sender,
            dispatches,
            request_connections: Arc::default(),
            event_connections: Arc::default(),
            servers: Vec::new(),
        }
    }

    fn listening(version: &str) -> Self {
        let mut fake = Self::new(version);
        fake.listen();
        fake
    }

    fn listen(&mut self) {
        let requests = UnixListener::bind(&self.sockets.requests).unwrap();
        let replies = Arc::clone(&self.replies);
        let log = Arc::clone(&self.log);
        let dispatches = self.dispatch_sender.clone();
        let connections = Arc::clone(&self.request_connections);
        self.servers.push(tokio::spawn(async move {
            loop {
                let (stream, _) = requests.accept().await.unwrap();
                connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(answer(
                    stream,
                    Arc::clone(&replies),
                    Arc::clone(&log),
                    dispatches.clone(),
                ));
            }
        }));
        let events = UnixListener::bind(&self.sockets.events).unwrap();
        let pushes = self.events.clone();
        let connections = Arc::clone(&self.event_connections);
        self.servers.push(tokio::spawn(async move {
            loop {
                let (stream, _) = events.accept().await.unwrap();
                // subscribed before it is counted, so no line pushed after the count is lost
                let receiver = pushes.subscribe();
                connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(send_events(stream, receiver));
            }
        }));
    }

    /// As Hyprland exits: the sockets are gone and the event connections close.
    fn exit(&mut self) {
        for server in self.servers.drain(..) {
            server.abort();
        }
        std::fs::remove_file(&self.sockets.requests).unwrap();
        std::fs::remove_file(&self.sockets.events).unwrap();
        self.hang_up();
    }

    fn push(&self, lines: &[&str]) {
        let lines = lines.iter().map(|line| (*line).to_owned()).collect();
        self.events.send(Push::Lines(lines)).unwrap();
    }

    fn hang_up(&self) {
        self.events.send(Push::HangUp).unwrap();
    }

    fn reply(&self, request: &str, reply: &[u8]) {
        self.replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request.to_owned(), reply.to_vec());
    }

    /// Changes a fixture's JSON before it is answered.
    fn edit(&self, request: &str, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
        let reply = replies.get_mut(request).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(reply).unwrap();
        edit(&mut json);
        *reply = serde_json::to_vec(&json).unwrap();
    }

    fn requests(&self, request: &str) -> usize {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|logged| *logged == request)
            .count()
    }

    fn all_requests(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn next_dispatch(&mut self) -> String {
        timeout(PATIENCE, self.dispatches.recv())
            .await
            .expect("no dispatch arrived")
            .unwrap()
    }

    /// No dispatch is pending: the commands sent so far were all dropped or answered.
    async fn no_dispatch(&mut self) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(self.dispatches.try_recv().ok(), None);
    }

    /// Waits until `request` was received `count` times.
    async fn wait_for_requests(&self, request: &str, count: usize) {
        timeout(PATIENCE, async {
            while self.requests(request) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("`{request}` wasn't received {count} times"));
    }

    /// Waits until `count` event connections are subscribed.
    async fn wait_for_events(&self, count: usize) {
        timeout(PATIENCE, async {
            while self.event_connections.load(Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the service didn't connect to the event socket");
    }
}

async fn answer(
    mut stream: UnixStream,
    replies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    log: Arc<Mutex<Vec<String>>>,
    dispatches: mpsc::UnboundedSender<String>,
) {
    let mut buffer = vec![0; 4096];
    let length = stream.read(&mut buffer).await.unwrap();
    buffer.truncate(length);
    let request = String::from_utf8(buffer).unwrap();
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request.clone());
    let key = if request.starts_with("dispatch ") {
        dispatches.send(request).unwrap();
        "dispatch".to_owned()
    } else {
        request
    };
    let reply = replies
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
        .unwrap_or_else(|| b"unknown request".to_vec());
    // the service may have gone away, which a test checks through its availability
    stream.write_all(&reply).await.unwrap_or_default();
    // dropping the stream closes the connection, as Hyprland does after a reply
}

async fn send_events(mut stream: UnixStream, mut pushes: broadcast::Receiver<Push>) {
    while let Ok(push) = pushes.recv().await {
        match push {
            Push::Lines(lines) => {
                let mut text = lines.join("\n");
                text.push('\n');
                stream.write_all(text.as_bytes()).await.unwrap_or_default();
            }
            Push::HangUp => return,
        }
    }
}

/// The running service, with the lines it sent to the runtime.
struct Started {
    running: Running<Hyprland>,
    requests: mpsc::UnboundedReceiver<String>,
    /// Whether a window reads the windows, so the service has read them once it is available.
    reading: bool,
}

/// What a window that shows the windows reads.
fn reading() -> DemandOf<Hyprland> {
    Demand::default()
        .read(compositor::CompositorView::WINDOWS)
        .read(compositor::CompositorView::WORKSPACES)
}

impl Started {
    /// Waits until the service is available, and has read the windows while a window reads them.
    async fn until_available(&mut self) {
        self.running.until_available().await;
        if self.reading {
            self.until(|state| !state.windows.is_empty()).await;
        }
    }

    async fn shutdown(self) {
        self.running.shutdown().await;
    }

    /// The state the service published last.
    fn state(&self) -> CompositorState {
        self.running.snapshot.borrow().value.compositor.clone()
    }

    /// What the `Hyprland` global shows, as published last.
    fn hyprland(&self) -> HyprlandView {
        self.running.snapshot.borrow().value.hyprland.clone()
    }

    /// Waits until the `Hyprland` global's view passes `check`.
    async fn until_hyprland(&mut self, check: impl Fn(&HyprlandView) -> bool) -> HyprlandView {
        let snapshot = until(&mut self.running.snapshot, |snapshot| {
            check(&snapshot.value.hyprland)
        })
        .await;
        snapshot.value.hyprland.clone()
    }

    /// Waits until the state passes `check`.
    async fn until(&mut self, check: impl Fn(&CompositorState) -> bool) -> CompositorState {
        let snapshot = until(&mut self.running.snapshot, |snapshot| {
            check(&snapshot.value.compositor)
        })
        .await;
        snapshot.value.compositor.clone()
    }
}

impl std::ops::Deref for Started {
    type Target = Running<Hyprland>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl std::ops::DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

/// Started with a window that reads the windows.
fn start(fake: &FakeHyprland) -> Started {
    let mut started = start_unread(fake);
    started.running.mailbox.demand(reading());
    started.reading = true;
    started
}

/// Started with no window reading the windows.
fn start_unread(fake: &FakeHyprland) -> Started {
    let (sender, requests) = mpsc::unbounded_channel();
    let config = HyprlandConfig::new(Some(fake.sockets.clone()), move |line| {
        sender.send(line.to_owned()).unwrap();
    })
    .with_xkb_registry(xkb_registry());
    Started {
        running: Running::start(config),
        requests,
        reading: false,
    }
}

/// Sends the action `command` stands for, as a window's callback would.
fn send(running: &Started, command: compositor::Command) {
    use compositor::Command;
    let mailbox = &running.mailbox;
    match command {
        Command::Focus(id) => mailbox.act(Activate { window_id: id.0 }),
        Command::Close(id) => mailbox.act(Close { window_id: id.0 }),
        Command::ActivateWorkspace(id) => mailbox.act(ActivateWorkspace { workspace_id: id.0 }),
        Command::MoveToWorkspace(id, workspace) => mailbox.act(MoveToWorkspace {
            window_id: id.0,
            workspace_id: workspace.0,
        }),
        Command::SetFloating(id, floating) => mailbox.act(SetFloating {
            window_id: id.0,
            floating,
        }),
        Command::SetFullscreen(id, fullscreen) => mailbox.act(SetFullscreen {
            window_id: id.0,
            fullscreen,
        }),
        Command::SetMinimized(id, minimized) => mailbox.act(SetMinimized {
            window_id: id.0,
            minimized,
        }),
        Command::SetKeyboardLayout(id) => mailbox.act(SetKeyboardLayout { layout_id: id }),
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

/// The service, available and connected to the event socket, with its state read once.
async fn started(fake: &FakeHyprland) -> Started {
    let mut running = start(fake);
    running.until_available().await;
    fake.wait_for_events(1).await;
    running.snapshot.borrow_and_update();
    running
}

/// As [`started`], with no window reading the windows.
async fn started_unread(fake: &FakeHyprland) -> Started {
    let mut running = start_unread(fake);
    running.until_available().await;
    fake.wait_for_events(1).await;
    running.snapshot.borrow_and_update();
    running
}

fn window_ids(state: &CompositorState) -> Vec<&str> {
    state.windows.iter().map(|w| w.id.0.as_str()).collect()
}

const READS: [&str; 3] = ["j/clients", "j/workspaces", "j/monitors"];

fn reads(fake: &FakeHyprland) -> Vec<usize> {
    READS.iter().map(|read| fake.requests(read)).collect()
}

fn focused_output(state: &CompositorState) -> Option<String> {
    compositor::focused_output(state)
}

#[tokio::test(start_paused = true)]
async fn an_unread_start_reads_no_windows_and_publishes_no_windows() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started_unread(&fake).await;
        assert_eq!(reads(&fake), [0, 1, 1]);
        let state = running.state();
        assert_eq!(state.windows.len(), 0);
        assert_eq!(state.workspaces.len(), 4);
        assert!(
            state
                .workspaces
                .iter()
                .all(|workspace| workspace.windows.is_empty())
        );
        assert_eq!(focused_output(&state).as_deref(), Some("DP-1"));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn events_about_windows_and_layers_read_nothing_while_no_window_reads_them() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started_unread(&fake).await;
        fake.push(&[
            "windowtitlev2>>5d0000a1,renamed",
            "openwindow>>5d0000a1,1,kitty,~",
            "activewindowv2>>5d0000a2",
            "fullscreen>>1",
            "openlayer>>panel",
            "closelayer>>panel",
            "closewindow>>5d0000a3",
            "custom>>atria call a",
        ]);
        // a workspace event is read, so its read proves the earlier lines were processed
        fake.push(&["workspacev2>>2,2"]);
        fake.wait_for_requests("j/workspaces", 2).await;
        assert_eq!(running.requests.recv().await.as_deref(), Some("call a"));
        assert_eq!(reads(&fake), [0, 2, 2]);
        assert_eq!(running.state().windows.len(), 0);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_focused_output_follows_the_monitor_events_with_no_reader() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started_unread(&fake).await;
        fake.edit("j/monitors", |monitors| {
            for monitor in monitors.as_array_mut().unwrap() {
                monitor["focused"] = (monitor["name"] == "eDP-1").into();
            }
        });
        fake.push(&["focusedmonv2>>eDP-1,3"]);
        let state = running
            .until(|state| focused_output(state).as_deref() == Some("eDP-1"))
            .await;
        assert_eq!(state.windows.len(), 0);
        assert_eq!(reads(&fake), [0, 2, 2]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_reader_appearing_reads_the_windows_once_and_leaving_drops_them() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started_unread(&fake).await;
        // the focus told meanwhile is kept
        fake.push(&["activewindowv2>>5d0000a1"]);
        fake.push(&["workspacev2>>2,2"]);
        fake.wait_for_requests("j/workspaces", 2).await;
        assert_eq!(reads(&fake), [0, 2, 2]);

        running.mailbox.demand(reading());
        let state = running.until(|state| !state.windows.is_empty()).await;
        assert!(
            state
                .windows
                .iter()
                .any(|window| window.focused && window.id.0 == "1a1")
        );
        assert_eq!(reads(&fake), [1, 2, 2], "the windows alone, once");

        running.mailbox.demand(Demand::default());
        fake.push(&["windowtitlev2>>5d0000a1,renamed", "openlayer>>panel"]);
        fake.push(&["workspacev2>>1,1"]);
        running.until(|state| state.windows.is_empty()).await;
        assert_eq!(
            reads(&fake),
            [1, 3, 3],
            "no window read since the reader left"
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_action_on_a_window_reads_the_windows_while_no_window_reads_them() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started_unread(&fake).await;
        send(&running, focus("1a1"));
        let dispatch = fake.next_dispatch().await;
        assert!(dispatch.contains("5d0000a1"), "{dispatch}");
        assert_eq!(reads(&fake), [1, 2, 2]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_whole_state_is_published_before_the_service_is_available() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = start(&fake);
        running.until_available().await;

        let state = running.state();
        assert_eq!(
            window_ids(&state),
            ["1a2", "1a1", "1a4", "1a3", "1a6", "1a5", "1a7", "1a8"]
        );
        assert_eq!(state.workspaces.len(), 4);
        assert!(state.windows[0].focused, "the window j/activewindow named");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_start_reads_once_and_keeps_one_event_connection() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        assert_eq!(fake.event_connections.load(Ordering::SeqCst), 1);
        assert_eq!(
            fake.all_requests(),
            [
                "j/version",
                "j/activewindow",
                "j/workspaces",
                "j/monitors",
                "j/devices",
                "submap",
                "j/clients"
            ],
            "0.57 is Lua only, so `j/status` isn't asked"
        );
        // seven requests, each on its own connection
        assert_eq!(fake.request_connections.load(Ordering::SeqCst), 7);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_silent_hyprland_wakes_nobody() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        let before = fake.all_requests();
        assert!(
            timeout(A_DAY, running.snapshot.changed()).await.is_err(),
            "the state changed with no event"
        );
        assert_eq!(fake.all_requests(), before, "a request without an event");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_events_is_read_once() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        assert_eq!(reads(&fake), [1, 1, 1]);

        fake.edit("j/clients", |clients| {
            clients[0]["title"] = "renamed".into();
        });
        // far more bytes than one read takes, in one write
        let burst: Vec<String> = (0..40)
            .map(|round| format!("windowtitlev2>>5d0000a1,renamed {round}"))
            .collect();
        let mut lines: Vec<&str> = burst.iter().map(String::as_str).collect();
        lines.push("workspacev2>>2,2");
        lines.push("submap>>none");
        fake.push(&lines);
        running
            .until(|state| state.windows.iter().any(|w| w.title == "renamed"))
            .await;
        // long enough for a second read to happen, were there one
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(reads(&fake), [2, 2, 2], "one read for the whole burst");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn events_that_change_nothing_read_nothing() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        fake.push(&[
            "submap>>resize",
            "bell>>",
            "workspace>>2",
            "activewindow>>kitty,~",
        ]);
        // a later event proves the earlier lines were processed
        fake.push(&["fullscreen>>0"]);
        fake.wait_for_requests("j/clients", 2).await;
        assert_eq!(reads(&fake), [2, 2, 2]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_focus_follows_the_active_window_event() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.edit("j/clients", |clients| {
            clients[0]["focusHistoryID"] = 0.into();
            clients[1]["focusHistoryID"] = 1.into();
        });
        fake.push(&["activewindowv2>>5d0000a1"]);
        let state = running
            .until(|state| state.windows.iter().any(|w| w.focused && w.id.0 == "1a1"))
            .await;
        assert_eq!(state.windows.iter().filter(|w| w.focused).count(), 1);
        assert_eq!(state.windows[0].id.0, "1a1");

        // a layer surface takes the keyboard: no window has the focus
        fake.push(&["activewindowv2>>"]);
        running
            .until(|state| state.windows.iter().all(|w| !w.focused))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn urgency_is_kept_from_the_event_until_the_window_is_focused() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.push(&["urgent>>5d0000a5"]);
        let state = running
            .until(|state| state.windows.iter().any(|w| w.urgent))
            .await;
        assert!(
            state
                .windows
                .iter()
                .find(|w| w.id.0 == "1a5")
                .unwrap()
                .urgent
        );
        assert!(
            state
                .workspaces
                .iter()
                .find(|w| w.id.0 == "2")
                .unwrap()
                .urgent
        );

        // another read doesn't forget it: the replies have no urgent flag
        fake.push(&["workspacev2>>1,1"]);
        fake.push(&["fullscreen>>0"]);
        running
            .until(|state| state.windows.iter().any(|w| w.urgent))
            .await;

        fake.push(&["activewindowv2>>5d0000a5"]);
        let state = running
            .until(|state| state.windows.iter().all(|w| !w.urgent))
            .await;
        assert!(state.workspaces.iter().all(|w| !w.urgent));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_that_retitles_itself_in_a_loop_costs_no_read() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        assert_eq!(reads(&fake), [1, 1, 1]);

        // one write each: a batch for every title
        for round in 0..40 {
            fake.push(&[&format!("windowtitlev2>>5d0000a1,title, {round}")]);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let state = running
            .until(|state| {
                state
                    .windows
                    .iter()
                    .any(|w| w.id.0 == "1a1" && w.title == "title, 39")
            })
            .await;
        assert!(state.windows.iter().any(|w| w.title != "title, 39"));
        assert_eq!(reads(&fake), [1, 1, 1]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn urgency_reaches_the_workspace_while_no_window_reads_the_windows() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started_unread(&fake).await;
        assert_eq!(reads(&fake), [0, 1, 1]);

        fake.push(&["urgent>>5d0000a5"]);
        let state = running
            .until(|state| state.workspaces.iter().any(|w| w.urgent))
            .await;
        assert!(state.workspaces.iter().any(|w| w.id.0 == "2" && w.urgent));

        fake.push(&["activewindowv2>>5d0000a5"]);
        running
            .until(|state| state.workspaces.iter().all(|w| !w.urgent))
            .await;
        // nothing is urgent: the windows are not read again
        let after = reads(&fake);
        fake.push(&["fullscreen>>0", "workspacev2>>1,1"]);
        fake.wait_for_requests("j/workspaces", after[1] + 1).await;
        assert_eq!(reads(&fake)[0], after[0]);
        assert_eq!(running.state().windows.len(), 0);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn urgency_ends_when_the_window_closes_and_its_address_is_reused() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.push(&["urgent>>5d0000a5"]);
        running
            .until(|state| state.windows.iter().any(|w| w.urgent))
            .await;
        // closed, and a window that gets the same address later isn't urgent
        fake.edit("j/clients", |clients| {
            let clients = clients.as_array_mut().unwrap();
            clients.retain(|client| client["address"] != "0x5d0000a5");
        });
        fake.push(&["closewindow>>5d0000a5"]);
        running
            .until(|state| !window_ids(state).contains(&"1a5"))
            .await;
        let readded = fixtures("0.57").remove("j/clients").unwrap();
        fake.reply("j/clients", &readded);
        fake.push(&["openwindow>>5d0000a5,2,foot,build"]);
        let state = running
            .until(|state| window_ids(state).contains(&"1a5"))
            .await;
        assert!(state.windows.iter().all(|w| !w.urgent));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_state_is_published_only_when_it_changed() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        // an event that changes nothing in the replies
        fake.push(&["fullscreen>>0"]);
        fake.wait_for_requests("j/clients", 2).await;
        assert!(
            timeout(A_DAY, running.snapshot.changed()).await.is_err(),
            "the same state woke the UI"
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn bindings_reach_the_runtime_as_requests_in_order() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.push(&[
            "custom>>atria call switcher-next",
            "custom>>something else",
            "custom>>atria",
            "custom>>atria show launcher",
            "exec>>atria call nope",
        ]);
        let received = timeout(PATIENCE, async {
            vec![
                running.requests.recv().await.unwrap(),
                running.requests.recv().await.unwrap(),
            ]
        })
        .await
        .unwrap();
        assert_eq!(received, ["call switcher-next", "show launcher"]);
        // a custom event doesn't change any state, so nothing is read again
        assert_eq!(reads(&fake), [1, 1, 1]);
        running.shutdown().await;
    });
}

fn focus(id: &str) -> compositor::Command {
    compositor::Command::Focus(compositor::WindowId(id.into()))
}

fn close(id: &str) -> compositor::Command {
    compositor::Command::Close(compositor::WindowId(id.into()))
}

fn activate(id: &str) -> compositor::Command {
    compositor::Command::ActivateWorkspace(compositor::WorkspaceId(id.into()))
}

#[tokio::test(start_paused = true)]
async fn commands_are_lua_dispatches_in_0_57() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        send(&running, focus("1a1"));
        send(&running, close("1a1"));
        send(&running, close("not-listed"));
        send(&running, activate("2"));
        send(&running, activate("name:web"));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ window = "address:0x5d0000a1" })"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.window.close({ window = "address:0x5d0000a1" })"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ workspace = "2" })"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ workspace = "name:web" })"#
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn commands_are_dispatcher_strings_in_0_55_with_a_hyprlang_config() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.55");
        let running = started(&fake).await;
        assert_eq!(fake.requests("j/status"), 1);
        send(&running, focus("1a1"));
        send(&running, close("1a1"));
        send(&running, activate("3"));
        send(&running, activate("name:web"));
        assert_eq!(
            fake.next_dispatch().await,
            "dispatch focuswindow address:0x5d0000a1"
        );
        assert_eq!(
            fake.next_dispatch().await,
            "dispatch closewindow address:0x5d0000a1"
        );
        assert_eq!(fake.next_dispatch().await, "dispatch workspace 3");
        assert_eq!(fake.next_dispatch().await, "dispatch workspace name:web");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_lua_config_on_0_55_gets_lua_dispatches() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.55");
        let lua = std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/0.55/status-lua.json"),
        )
        .unwrap();
        fake.reply("j/status", &lua);
        let running = started(&fake).await;
        send(&running, focus("1a1"));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ window = "address:0x5d0000a1" })"#
        );
        running.shutdown().await;
    });
}

fn move_to(id: &str, workspace: &str) -> compositor::Command {
    compositor::Command::MoveToWorkspace(
        compositor::WindowId(id.into()),
        compositor::WorkspaceId(workspace.into()),
    )
}

fn set_floating(id: &str, floating: bool) -> compositor::Command {
    compositor::Command::SetFloating(compositor::WindowId(id.into()), floating)
}

fn set_fullscreen(id: &str, fullscreen: bool) -> compositor::Command {
    compositor::Command::SetFullscreen(compositor::WindowId(id.into()), fullscreen)
}

#[tokio::test(start_paused = true)]
async fn window_actions_are_lua_dispatches_in_0_57() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        send(&running, move_to("1a1", "name:web"));
        send(&running, move_to("1a1", "2"));
        // the window isn't listed, or the workspace is a name nobody lists
        send(&running, move_to("not-listed", "2"));
        send(&running, move_to("1a1", "name:nothing"));
        send(&running, set_floating("1a1", true));
        running.mailbox.settled().await;
        send(&running, set_floating("1a1", false));
        running.mailbox.settled().await;
        send(&running, set_fullscreen("1a1", true));
        running.mailbox.settled().await;
        send(&running, set_fullscreen("1a1", false));
        // Hyprland has no minimize: nothing is dispatched
        send(
            &running,
            compositor::Command::SetMinimized(compositor::WindowId("1a1".into()), true),
        );
        send(&running, set_floating("not-listed", true));
        for expected in [
            r#"dispatch hl.dsp.window.move({ workspace = "name:web", follow = false, window = "address:0x5d0000a1" })"#,
            r#"dispatch hl.dsp.window.move({ workspace = "2", follow = false, window = "address:0x5d0000a1" })"#,
            r#"dispatch hl.dsp.window.float({ action = "enable", window = "address:0x5d0000a1" })"#,
            r#"dispatch hl.dsp.window.float({ action = "disable", window = "address:0x5d0000a1" })"#,
            r#"dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", action = "set", window = "address:0x5d0000a1" })"#,
            r#"dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", action = "unset", window = "address:0x5d0000a1" })"#,
        ] {
            assert_eq!(fake.next_dispatch().await, expected);
        }
        fake.no_dispatch().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn window_actions_are_dispatcher_strings_in_0_55_with_a_hyprlang_config() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.55");
        let running = started(&fake).await;
        send(&running, move_to("1a1", "3"));
        send(&running, set_floating("1a1", true));
        running.mailbox.settled().await;
        send(&running, set_floating("1a1", false));
        running.mailbox.settled().await;
        send(&running, set_fullscreen("1a1", true));
        running.mailbox.settled().await;
        send(&running, set_fullscreen("1a1", false));
        for expected in [
            "dispatch movetoworkspacesilent 3,address:0x5d0000a1",
            "dispatch setfloating address:0x5d0000a1",
            "dispatch settiled address:0x5d0000a1",
            // the dispatcher acts on the focused window: the window gets the focus first
            "dispatch focuswindow address:0x5d0000a1",
            "dispatch fullscreen 0 set",
            "dispatch focuswindow address:0x5d0000a1",
            "dispatch fullscreen 0 unset",
        ] {
            assert_eq!(fake.next_dispatch().await, expected);
        }
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_keyboard_layouts_are_read_at_the_start() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        let state = running.state();
        // the main keyboard has two layouts, the other one: the main one is shown
        assert_eq!(
            state.keyboard_layouts,
            [
                layout("us", "English (US)"),
                layout("de(nodeadkeys)", "German (no dead keys)")
            ]
        );
        assert_eq!(state.keyboard_layout, Some(0));
        assert_eq!(fake.requests("j/devices"), 1);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_start_on_the_second_layout_knows_it_from_the_registry_names() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        fake.edit("j/devices", |devices| {
            devices["keyboards"][1]["active_keymap"] = "German (no dead keys)".into();
        });
        let mut running = started(&fake).await;
        assert_eq!(running.state().keyboard_layout, Some(1));
        // and the first layout is the other description
        fake.edit("j/devices", |devices| {
            devices["keyboards"][1]["active_keymap"] = "English (US)".into();
        });
        fake.push(&["activelayout>>at-translated-set-2-keyboard,English (US)"]);
        running
            .until(|state| state.keyboard_layout == Some(0))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_activelayout_event_reads_the_keyboards_and_nothing_else() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        assert_eq!(reads(&fake), [1, 1, 1]);

        fake.edit("j/devices", |devices| {
            devices["keyboards"][1]["active_keymap"] = "German".into();
        });
        fake.push(&["activelayout>>at-translated-set-2-keyboard,German"]);
        running
            .until(|state| state.keyboard_layout == Some(1))
            .await;
        assert_eq!(fake.requests("j/devices"), 2);
        assert_eq!(reads(&fake), [1, 1, 1], "the windows weren't read again");

        // events that don't concern a keyboard read no devices
        fake.push(&["fullscreen>>0"]);
        fake.wait_for_requests("j/clients", 2).await;
        assert_eq!(fake.requests("j/devices"), 2);
        // and back, learned: the description is the first layout's
        fake.edit("j/devices", |devices| {
            devices["keyboards"][1]["active_keymap"] = "English (US)".into();
        });
        fake.push(&["activelayout>>at-translated-set-2-keyboard,English (US)"]);
        running
            .until(|state| state.keyboard_layout == Some(0))
            .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_reload_reads_the_keyboards_again_and_a_changed_config_changes_the_layouts() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.edit("j/devices", |devices| {
            devices["keyboards"][1]["layout"] = "us,de,fr".into();
            devices["keyboards"][1]["variant"] = ",nodeadkeys".into();
        });
        fake.push(&["configreloaded>>"]);
        running
            .until(|state| {
                state.keyboard_layouts
                    == [
                        layout("us", "English (US)"),
                        layout("de(nodeadkeys)", "German (no dead keys)"),
                        layout("fr", "French"),
                    ]
            })
            .await;
        assert_eq!(fake.requests("j/devices"), 2);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_keyboard_layout_is_switched_by_id_in_either_language() {
    local!(async {
        for version in ["0.57", "0.55"] {
            let fake = FakeHyprland::listening(version);
            fake.reply("switchxkblayout all 1", b"ok");
            let running = started(&fake).await;
            send(
                &running,
                compositor::Command::SetKeyboardLayout("de(nodeadkeys)".into()),
            );
            running.mailbox.settled().await;
            // an id outside the layouts is dropped
            send(
                &running,
                compositor::Command::SetKeyboardLayout("fr".into()),
            );
            running.mailbox.settled().await;
            send(
                &running,
                compositor::Command::SetKeyboardLayout("us".into()),
            );
            fake.reply("switchxkblayout all 0", b"ok");
            fake.wait_for_requests("switchxkblayout all 0", 1).await;
            let switches: Vec<String> = fake
                .all_requests()
                .into_iter()
                .filter(|request| request.starts_with("switchxkblayout"))
                .collect();
            assert_eq!(
                switches,
                ["switchxkblayout all 1", "switchxkblayout all 0"],
                "{version}"
            );
            running.shutdown().await;
        }
    });
}

#[tokio::test(start_paused = true)]
async fn version_0_54_has_no_lua_and_is_not_asked_for_its_status() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.55");
        fake.edit("j/version", |version| version["version"] = "0.54.3".into());
        let running = started(&fake).await;
        assert_eq!(fake.requests("j/status"), 0);
        send(&running, focus("1a1"));
        assert_eq!(
            fake.next_dispatch().await,
            "dispatch focuswindow address:0x5d0000a1"
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_id_that_isnt_listed_does_nothing() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        for command in [
            focus("deadbeef"),
            // listed by Hyprland, not by Compositor: unmapped, and on a hidden special workspace
            focus("1aa"),
            focus("1a9"),
            activate("name:nothing"),
            // the special workspace isn't a workspace here
            activate("special:scratch"),
            activate(""),
        ] {
            send(&running, command);
        }
        fake.no_dispatch().await;
        running.shutdown().await;
    });
}

/// A number no workspace has is made by Hyprland when it is shown or moved to, as sway makes a
/// workspace by its name; a name nobody lists can't be written into a request.
#[tokio::test(start_paused = true)]
async fn a_workspace_number_nobody_lists_is_made_by_showing_it_or_moving_to_it() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        send(&running, activate("9"));
        send(&running, move_to("1a1", "9"));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ workspace = "9" })"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.window.move({ workspace = "9", follow = false, window = "address:0x5d0000a1" })"#
        );
        // not a number as the state writes it
        for id in ["09", "0", "-1", "9 ", "name:nothing"] {
            send(&running, activate(id));
            send(&running, move_to("1a1", id));
        }
        fake.no_dispatch().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn nothing_from_a_config_is_spliced_into_a_request() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        // ids a config could pass back: a request that closes the call, a second dispatch, a
        // newline
        for id in [
            r#"1a1" }); hl.dsp.exit({}); ("#,
            "1a1\nj/clients",
            r#"1"}); hl.dsp.exit({}); ("#,
            "name:web\"}); hl.dsp.exit({}); (\"",
            "name:web\nj/version",
            "2; dispatch exit",
        ] {
            send(&running, focus(id));
            send(&running, activate(id));
        }
        fake.no_dispatch().await;
        assert!(
            fake.all_requests()
                .iter()
                .all(|request| !request.contains("exit")),
            "{:?}",
            fake.all_requests()
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_workspace_name_hyprland_reports_is_written_into_a_lua_string_escaped() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        for request in ["j/workspaces", "j/clients", "j/monitors"] {
            fake.edit(request, |json| {
                let text = json.to_string().replace(r#""web""#, r#""we\"b\\""#);
                *json = serde_json::from_str(&text).unwrap();
            });
        }
        let running = started(&fake).await;
        let id = r#"name:we"b\"#;
        assert!(
            running
                .state()
                .workspaces
                .iter()
                .any(|workspace| workspace.id.0 == id),
            "{:?}",
            running.state().workspaces
        );
        send(&running, activate(id));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ workspace = "name:we\"b\\" })"#
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_workspace_name_with_a_control_character_cannot_be_activated() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        for request in ["j/workspaces", "j/clients", "j/monitors"] {
            fake.edit(request, |json| {
                let text = json.to_string().replace(r#""web""#, r#""we\nb""#);
                *json = serde_json::from_str(&text).unwrap();
            });
        }
        let running = started(&fake).await;
        send(&running, activate("name:we\nb"));
        fake.no_dispatch().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_command_hyprland_refuses_is_logged_and_the_run_goes_on() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        fake.reply("dispatch", b"Invalid dispatcher");
        let running = started(&fake).await;
        send(&running, focus("1a1"));
        fake.next_dispatch().await;
        fake.reply("dispatch", b"ok");
        send(&running, focus("1a4"));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.focus({ window = "address:0x5d0000a4" })"#
        );
        assert_eq!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_hyprland_before_0_54_is_not_supported_and_stays_so() {
    local!(async {
        for version in ["0.53.3", "0.41.2", "unknown", ""] {
            let fake = FakeHyprland::listening("0.57");
            fake.edit("j/version", |json| json["version"] = version.into());
            let mut running = start(&fake);
            let Availability::Unavailable { reason, detail } = running.until_unavailable().await
            else {
                panic!("available");
            };
            assert_eq!(reason, UnavailableReason::NotSupported, "{version}");
            assert!(detail.contains("0.54"), "{detail}");
            assert_eq!(fake.requests("j/clients"), 0, "{version}: nothing is read");
            assert!(
                timeout(A_DAY, running.availability.changed())
                    .await
                    .is_err(),
                "restarted for {version}: {:?}",
                running.availability.borrow().clone()
            );
            running.shutdown().await;
        }
    });
}

#[tokio::test(start_paused = true)]
async fn a_missing_socket_is_unavailable_until_hyprland_is_there() {
    local!(async {
        let mut fake = FakeHyprland::new("0.57");
        let mut running = start(&fake);
        let Availability::Unavailable { reason, .. } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::NotRunning);
        fake.listen();
        running.until_available().await;
        assert_eq!(window_ids(&running.state()).len(), 8);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_hyprland_ends_only_when_both_sockets_exist() {
    local!(async {
        let dir = TempDir::new().unwrap();
        let sockets = Sockets::in_dir(dir.path());
        let config = HyprlandConfig::new(Some(sockets.clone()), |_| {});
        let cause = atria_hyprland::Error::Closed;
        let mut waiting = <Hyprland as Service>::retry_when(&config, &cause)
            .into_wait()
            .unwrap();
        assert!(timeout(Duration::from_secs(1), &mut waiting).await.is_err());

        // Hyprland creates the request socket first: the event socket is still missing
        let _requests = UnixListener::bind(&sockets.requests).unwrap();
        assert!(timeout(Duration::from_secs(1), &mut waiting).await.is_err());

        let _events = UnixListener::bind(&sockets.events).unwrap();
        timeout(PATIENCE, waiting).await.unwrap().unwrap();
    });
}

#[tokio::test(start_paused = true)]
async fn hyprland_exiting_ends_the_run_and_its_return_starts_another() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.exit();
        running.until_unavailable().await;
        assert_eq!(
            running.state().windows.len(),
            8,
            "the last state stays while unavailable"
        );

        fake.edit("j/clients", |clients| {
            clients.as_array_mut().unwrap().truncate(2);
        });
        fake.listen();
        running.until_available().await;
        running.until(|state| state.windows.len() == 2).await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_closed_event_connection_is_retried() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        fake.hang_up();
        running.until_unavailable().await;
        running.until_available().await;
        fake.wait_for_events(2).await;
        assert_eq!(fake.event_connections.load(Ordering::SeqCst), 2);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_reply_that_isnt_json_is_a_retry_not_a_panic() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        fake.reply("j/clients", b"unknown request");
        let mut running = start(&fake);
        let Availability::Unavailable { reason, detail } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::Restarting);
        assert!(
            detail.contains("parsing Hyprland's reply to `j/clients`"),
            "{detail}"
        );
        // and recovers once it answers properly
        fake.reply("j/clients", &fixtures("0.57").remove("j/clients").unwrap());
        running.until_available().await;
        running.shutdown().await;
    });
}

#[test]
fn the_service_declares_the_compositor_global_the_runtime_needs() {
    let definition = Hyprland::definition();
    let names: Vec<&str> = definition
        .globals
        .iter()
        .map(|global| global.name)
        .collect();
    let global = |name: &str| {
        definition
            .globals
            .iter()
            .find(|global| global.name == name)
            .unwrap_or_else(|| panic!("no {name} among {names:?}"))
    };
    assert_eq!(
        global("Hyprland").needed,
        atria_core::definition::Needed::ByReference
    );
    assert_eq!(
        global("Compositor").needed,
        atria_core::definition::Needed::Always
    );
    let shared = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../compositor/ui/compositor.slint"),
    )
    .unwrap();
    assert_eq!(global("Compositor").slint(), shared);
}

#[test]
fn the_generated_file_is_the_committed_one() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    atria_core::definition::check_generated(
        // the Hyprland global alone: Compositor's file lives in its own crate
        &atria_core::definition::Definition::new("hyprland")
            .global(Hyprland::definition().globals.remove(0)),
        &dir,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[tokio::test(start_paused = true)]
async fn the_global_shows_the_state_and_names_the_focused_output() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        let state = (*running.running.snapshot.borrow().value).clone();
        let definition = Hyprland::definition();
        let global = &definition.globals[1];
        let shown = Properties::of(global, Some(&state));

        let Some(Value::List(windows)) = shown.get("windows") else {
            panic!("no windows");
        };
        assert_eq!(windows.len(), 8);
        assert_eq!(windows[0].field("id"), Some(&Value::from("1a2")));
        let Some(Value::List(workspaces)) = shown.get("workspaces") else {
            panic!("no workspaces");
        };
        assert_eq!(workspaces.len(), 4);
        let Some(Value::String(id)) = workspaces[0].field("id") else {
            panic!("no workspace id");
        };
        let front = compositor::FrontOf {
            workspace_id: id.clone(),
        };
        assert_ne!(front.answer_over(&state, &()), "");
        let of = compositor::WindowsOf {
            workspace_id: id.clone(),
        };
        let windows = of.answer_over(&state, &());
        assert_eq!(
            windows.first().map(|window| window.workspace_id.as_str()),
            Some(id.as_str())
        );
        assert_eq!(
            global.focused_output(&state).as_deref(),
            Some("DP-1"),
            "the output of the focused workspace"
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn without_sockets_the_service_is_not_configured() {
    local!(async {
        let mut running = Running::<Hyprland>::start(HyprlandConfig::new(None, |_| {}));
        let Availability::Unavailable { reason, .. } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::NotConfigured);
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err()
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_vanished_instance_directory_is_waited_for_without_a_retry_loop() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let mut running = started(&fake).await;
        let directory = fake.sockets.events.parent().unwrap().to_owned();
        fake.exit();
        std::fs::remove_dir(&directory).unwrap();
        // the closed connection restarts the run once; the restart finds no socket
        until(&mut running.availability, |availability| {
            matches!(
                availability,
                Availability::Unavailable {
                    reason: UnavailableReason::NotRunning,
                    ..
                }
            )
        })
        .await;
        // a signature names one instance: its directory doesn't come back, and nothing retries
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err(),
            "restarted: {:?}",
            running.availability.borrow().clone()
        );
        running.shutdown().await;
    });
}

#[test]
fn only_a_call_of_the_workspaces_windows_keeps_the_windows_followed() {
    let definition = Hyprland::definition();
    let mut demanded = Demanded::default();
    demanded.read(compositor::CompositorView::WORKSPACES);
    let reading = definition.demand(&demanded, &mut |_| {});
    assert!(!reading.reads(compositor::CompositorView::WINDOWS));
    assert!(reading.reads(compositor::CompositorView::WORKSPACES));
    for callback in ["windows-of", "front-of"] {
        let mut demanded = Demanded::default();
        demanded.call("Compositor", callback, vec![Value::from("1")], 1.0);
        let calling = definition.demand(&demanded, &mut |_| {});
        assert!(
            calling.reads(compositor::CompositorView::WINDOWS),
            "{callback}"
        );
    }
}

/// The service of `fake` with a window that reads only the special workspaces.
fn start_special(fake: &FakeHyprland) -> Started {
    let started = start_unread(fake);
    started
        .running
        .mailbox
        .demand(Demand::default().read(HyprlandView::SPECIAL_WORKSPACES));
    started
}

#[tokio::test(start_paused = true)]
async fn the_language_is_the_one_dispatch_takes() {
    local!(async {
        for (version, language) in [
            ("0.57", HyprlandLanguage::Lua),
            ("0.55", HyprlandLanguage::Hyprlang),
        ] {
            let fake = FakeHyprland::listening(version);
            let running = started_unread(&fake).await;
            assert_eq!(running.hyprland().language, language, "{version}");
            running.shutdown().await;
        }
        let fake = FakeHyprland::listening("0.55");
        fake.reply(
            "j/status",
            &std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/0.55/status-lua.json"),
            )
            .unwrap(),
        );
        let running = started_unread(&fake).await;
        assert_eq!(running.hyprland().language, HyprlandLanguage::Lua);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_submap_is_read_at_the_start_and_follows_the_events_with_no_read() {
    local!(async {
        // the default submap is `default` in the reply and empty in the events
        let fake = FakeHyprland::listening("0.57");
        let mut running = started_unread(&fake).await;
        assert_eq!(running.hyprland().submap, "");
        let before = reads(&fake);
        fake.push(&["submap>>resize"]);
        assert_eq!(
            running
                .until_hyprland(|view| view.submap == "resize")
                .await
                .submap,
            "resize"
        );
        fake.push(&["submap>>"]);
        running.until_hyprland(|view| view.submap.is_empty()).await;
        fake.push(&["submap>>resize", "submap>>reset"]);
        fake.push(&["submap>>other"]);
        running.until_hyprland(|view| view.submap == "other").await;
        assert_eq!(
            reads(&fake),
            before,
            "an event names the submap, nothing is read"
        );
        running.shutdown().await;

        // a service that starts in a submap
        let fake = FakeHyprland::listening("0.57");
        fake.reply("submap", b"resize\n");
        let running = started_unread(&fake).await;
        assert_eq!(running.hyprland().submap, "resize");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn special_workspaces_are_empty_until_a_window_reads_them_and_list_the_ones_with_windows() {
    local!(async {
        for version in ["0.57", "0.55"] {
            let fake = FakeHyprland::listening(version);
            let running = started_unread(&fake).await;
            assert_eq!(running.hyprland().special_workspaces, [], "{version}");
            running.shutdown().await;

            let mut running = start_special(&fake);
            running.running.until_available().await;
            let view = running
                .until_hyprland(|view| !view.special_workspaces.is_empty())
                .await;
            assert_eq!(view.special_workspaces.len(), 1, "{version}");
            let scratch = &view.special_workspaces[0];
            assert_eq!(scratch.id, "scratch");
            assert_eq!(
                (scratch.output.as_str(), scratch.shown),
                ("", false),
                "hidden"
            );
            let ids: Vec<&str> = scratch
                .windows
                .iter()
                .map(|window| window.id.as_str())
                .collect();
            assert_eq!(ids, ["1a9"]);
            let window = &scratch.windows[0];
            assert_eq!(
                (
                    window.app_id.as_str(),
                    window.title.as_str(),
                    window.floating,
                    window.urgent
                ),
                ("scratch-term", "scratch", true, false)
            );
            // a window that only this global reads follows the windows, which Compositor doesn't show
            assert!(
                running
                    .state()
                    .windows
                    .iter()
                    .all(|window| window.id.0 != "1a9")
            );

            // shown on DP-1, and a second window joins it, the one focused last first
            fake.edit("j/monitors", |monitors| {
                monitors[0]["specialWorkspace"] = if version == "0.57" {
                    serde_json::json!({"address": "special:scratch", "type": "special", "name": "special:scratch"})
                } else {
                    serde_json::json!({"id": -98, "name": "special:scratch"})
                };
            });
            fake.edit("j/clients", |clients| {
                let clients = clients.as_array_mut().unwrap();
                let mut second = clients
                    .iter()
                    .find(|c| c["stableId"] == "1a9")
                    .unwrap()
                    .clone();
                second["stableId"] = "1ab".into();
                second["address"] = "0x5d0000ab".into();
                second["focusHistoryID"] = 0.into();
                clients.push(second);
            });
            fake.push(&["activespecialv2>>special:scratch,special:scratch,DP-1"]);
            let view = running
                .until_hyprland(|view| {
                    view.special_workspaces
                        .first()
                        .is_some_and(|row| row.output == "DP-1" && row.shown)
                })
                .await;
            let ids: Vec<&str> = view.special_workspaces[0]
                .windows
                .iter()
                .map(|window| window.id.as_str())
                .collect();
            assert_eq!(ids, ["1ab", "1a9"]);
            running.shutdown().await;
        }
    });
}

#[tokio::test(start_paused = true)]
async fn only_a_read_of_the_special_workspaces_keeps_the_windows_followed() {
    let definition = Hyprland::definition();
    let mut demanded = Demanded::default();
    demanded.read(HyprlandView::SPECIAL_WORKSPACES);
    let reading = definition.demand(&demanded, &mut |_| {});
    assert!(reading.reads(HyprlandView::SPECIAL_WORKSPACES));
    assert!(!reading.reads(compositor::CompositorView::WINDOWS));
    let mut demanded = Demanded::default();
    demanded.read(compositor::CompositorView::WORKSPACES);
    let reading = definition.demand(&demanded, &mut |_| {});
    assert!(!reading.reads(HyprlandView::SPECIAL_WORKSPACES));
}

#[tokio::test(start_paused = true)]
async fn a_special_workspace_is_shown_and_filled_by_name_in_either_language() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        let mailbox = &running.mailbox;
        mailbox.act(SetSpecialShown {
            special_workspace_id: "scratch".into(),
            shown: true,
        });
        mailbox.act(MoveToSpecial {
            window_id: "1a1".into(),
            special_workspace_id: "a\"b".into(),
        });
        // a window of a hidden special workspace is listed too
        mailbox.act(MoveToSpecial {
            window_id: "1a9".into(),
            special_workspace_id: "other".into(),
        });
        mailbox.act(MoveToSpecial {
            window_id: "not-listed".into(),
            special_workspace_id: "x".into(),
        });
        mailbox.act(SetSpecialShown {
            special_workspace_id: "a\nb".into(),
            shown: true,
        });
        mailbox.act(SetSpecialShown {
            special_workspace_id: String::new(),
            shown: true,
        });
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.workspace.toggle_special("scratch")"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.window.move({ workspace = "special:a\"b", follow = false, window = "address:0x5d0000a1" })"#
        );
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.window.move({ workspace = "special:other", follow = false, window = "address:0x5d0000a9" })"#
        );
        fake.no_dispatch().await;
        running.shutdown().await;

        let mut fake = FakeHyprland::listening("0.55");
        let running = started(&fake).await;
        let mailbox = &running.mailbox;
        mailbox.act(SetSpecialShown {
            special_workspace_id: "scratch".into(),
            shown: true,
        });
        mailbox.act(MoveToSpecial {
            window_id: "1a1".into(),
            special_workspace_id: "scratch".into(),
        });
        mailbox.act(MoveToSpecial {
            window_id: "1a1".into(),
            special_workspace_id: "a,b".into(),
        });
        mailbox.act(SetSpecialShown {
            special_workspace_id: "a ".into(),
            shown: true,
        });
        assert_eq!(
            fake.next_dispatch().await,
            "dispatch togglespecialworkspace scratch"
        );
        assert_eq!(
            fake.next_dispatch().await,
            "dispatch movetoworkspacesilent special:scratch,address:0x5d0000a1"
        );
        fake.no_dispatch().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_special_workspace_is_toggled_only_when_it_is_not_as_wanted() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        // no window reads the windows, so each call reads them again
        let running = started_unread(&fake).await;
        let mailbox = &running.mailbox;
        let set = |name: &str, shown| SetSpecialShown {
            special_workspace_id: name.into(),
            shown,
        };
        // hidden, and one no monitor shows and no window is on counts as hidden
        mailbox.act(set("scratch", false));
        mailbox.act(set("unlisted", false));
        fake.no_dispatch().await;
        mailbox.act(set("scratch", true));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.workspace.toggle_special("scratch")"#
        );
        mailbox.act(set("unlisted", true));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.workspace.toggle_special("unlisted")"#
        );

        fake.edit("j/monitors", |monitors| {
            monitors[0]["specialWorkspace"] = serde_json::json!({"address": "special:scratch", "type": "special", "name": "special:scratch"});
        });
        mailbox.act(set("scratch", true));
        fake.no_dispatch().await;
        mailbox.act(set("scratch", false));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.workspace.toggle_special("scratch")"#
        );

        // a monitor shows one without windows
        fake.edit("j/monitors", |monitors| {
            monitors[0]["specialWorkspace"] = serde_json::json!({"address": "special:empty", "type": "special", "name": "special:empty"});
        });
        mailbox.act(set("empty", true));
        fake.no_dispatch().await;
        mailbox.act(set("empty", false));
        assert_eq!(
            fake.next_dispatch().await,
            r#"dispatch hl.dsp.workspace.toggle_special("empty")"#
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_moved_to_a_special_workspace_is_found_while_no_window_reads_the_windows() {
    local!(async {
        let mut fake = FakeHyprland::listening("0.57");
        let running = started_unread(&fake).await;
        running.mailbox.act(MoveToSpecial {
            window_id: "1a1".into(),
            special_workspace_id: "scratch".into(),
        });
        let dispatch = fake.next_dispatch().await;
        assert!(dispatch.contains("0x5d0000a1"), "{dispatch}");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn dispatch_runs_the_text_as_written_and_reads_the_state_again() {
    local!(async {
        for (version, text) in [
            ("0.57", r#"hl.dsp.exec_cmd("foot")"#),
            ("0.55", "exec foot"),
        ] {
            let mut fake = FakeHyprland::listening(version);
            let running = started(&fake).await;
            let before = reads(&fake);
            running.mailbox.act(Dispatch {
                command: text.into(),
            });
            assert_eq!(fake.next_dispatch().await, format!("dispatch {text}"));
            fake.wait_for_requests("j/monitors", before[2] + 1).await;
            assert_eq!(
                reads(&fake),
                [before[0] + 1, before[1] + 1, before[2] + 1],
                "{version}"
            );
            // a refused one is logged and the run goes on
            fake.reply("dispatch", b"Invalid dispatcher");
            running.mailbox.act(Dispatch {
                command: "bad".into(),
            });
            assert_eq!(fake.next_dispatch().await, "dispatch bad");
            assert_eq!(
                running.availability.borrow().clone(),
                Availability::Available
            );
            running.shutdown().await;
        }
    });
}

#[tokio::test(start_paused = true)]
async fn run_sends_the_request_as_written_and_reads_the_state_again() {
    local!(async {
        let fake = FakeHyprland::listening("0.55");
        fake.reply("keyword general:gaps_out 0", b"ok");
        let running = started(&fake).await;
        let before = reads(&fake);
        running.mailbox.act(Run {
            request: "keyword general:gaps_out 0".into(),
        });
        fake.wait_for_requests("keyword general:gaps_out 0", 1)
            .await;
        fake.wait_for_requests("j/monitors", before[2] + 1).await;
        assert_eq!(reads(&fake), [before[0] + 1, before[1] + 1, before[2] + 1]);
        assert_eq!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn refresh_reads_the_layout_and_the_windows_only_while_they_are_followed() {
    local!(async {
        let fake = FakeHyprland::listening("0.57");
        let running = started(&fake).await;
        let before = reads(&fake);
        running.mailbox.act(Refresh);
        fake.wait_for_requests("j/clients", before[0] + 1).await;
        assert_eq!(reads(&fake), [before[0] + 1, before[1] + 1, before[2] + 1]);
        running.shutdown().await;

        let fake = FakeHyprland::listening("0.57");
        let running = started_unread(&fake).await;
        let before = reads(&fake);
        running.mailbox.act(Refresh);
        fake.wait_for_requests("j/monitors", before[2] + 1).await;
        assert_eq!(reads(&fake), [before[0], before[1] + 1, before[2] + 1]);
        running.shutdown().await;
    });
}
