//! The niri service on the actor runtime, against a fake niri on a temporary socket: the state it
//! publishes from the events, the events that change it and those that don't, its commands, and
//! how each failure recovers.
//!
//! The fixtures are recorded from niri 26.04 in a nested session (`docs/testing.md`). The fake
//! follows the connection model of niri's IPC: a connection that sends `"EventStream"` gets the
//! reply, the whole state and then events, one JSON value per line; any other connection takes
//! requests, one reply line each.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_compositor as compositor;
use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, Command, CompositorState, KeyboardLayout, MoveToWorkspace,
    SetFloating, SetFullscreen, SetKeyboardLayout, SetMinimized, Window, WindowId, WorkspaceId,
};
use atria_core::actor::{Demand, DemandOf, Service};
use atria_core::definition::{Service as _, Value};
use atria_core::{Availability, UnavailableReason};
use atria_niri::{Action, Niri, NiriConfig, NiriView, SetOverviewOpen};
use atria_test_support::{Properties, Running, until};
use serde_json::{Value as Json, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;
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

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The lines of a recorded event stream.
fn lines(name: &str) -> Vec<String> {
    fixture(name).lines().map(str::to_owned).collect()
}

#[derive(Debug, Clone)]
enum Push {
    /// Lines written to every event connection in one write.
    Lines(Vec<String>),
    HangUp,
}

/// A niri that answers from fixtures and sends the event lines a test pushes.
struct FakeNiri {
    _dir: TempDir,
    socket: PathBuf,
    /// What a new event connection gets first: the reply to `EventStream` and the whole state.
    initial: Arc<Mutex<Vec<String>>>,
    /// The reply line to each kind of request: `Version`, `Outputs`, `Action`.
    replies: Arc<Mutex<std::collections::HashMap<&'static str, String>>>,
    /// Every request received, in order.
    log: Arc<Mutex<Vec<String>>>,
    events: broadcast::Sender<Push>,
    request_connections: Arc<AtomicUsize>,
    event_connections: Arc<AtomicUsize>,
    servers: Vec<JoinHandle<()>>,
}

impl FakeNiri {
    /// A fake that doesn't listen yet.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let replies = std::collections::HashMap::from([
            ("Version", fixture("reply-version.json")),
            ("Outputs", fixture("reply-outputs.json")),
            ("Action", "{\"Ok\":\"Handled\"}\n".to_owned()),
        ]);
        Self {
            socket: dir.path().join("niri.sock"),
            _dir: dir,
            initial: Arc::new(Mutex::new(lines("events-initial-state.jsonl"))),
            replies: Arc::new(Mutex::new(replies)),
            log: Arc::default(),
            events: broadcast::channel(64).0,
            request_connections: Arc::default(),
            event_connections: Arc::default(),
            servers: Vec::new(),
        }
    }

    fn listening() -> Self {
        let mut fake = Self::new();
        fake.listen();
        fake
    }

    fn listen(&mut self) {
        let listener = UnixListener::bind(&self.socket).unwrap();
        let shared = (
            Arc::clone(&self.initial),
            Arc::clone(&self.replies),
            Arc::clone(&self.log),
            self.events.clone(),
            Arc::clone(&self.request_connections),
            Arc::clone(&self.event_connections),
        );
        self.servers.push(tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(serve(stream, shared.clone()));
            }
        }));
    }

    /// As niri exits: the socket is gone and the event connections close.
    fn exit(&mut self) {
        for server in self.servers.drain(..) {
            server.abort();
        }
        std::fs::remove_file(&self.socket).unwrap();
        self.hang_up();
    }

    fn push(&self, lines: &[&str]) {
        let lines = lines.iter().map(|line| (*line).to_owned()).collect();
        self.events.send(Push::Lines(lines)).unwrap();
    }

    fn push_all(&self, lines: &[String]) {
        self.events.send(Push::Lines(lines.to_vec())).unwrap();
    }

    fn hang_up(&self) {
        self.events.send(Push::HangUp).unwrap();
    }

    fn reply(&self, kind: &'static str, reply: &str) {
        self.replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(kind, format!("{reply}\n"));
    }

    /// Changes the payload of the first state's line `name`.
    fn edit(&self, name: &str, edit: impl FnOnce(&mut Json)) {
        let mut initial = self.initial.lock().unwrap_or_else(PoisonError::into_inner);
        let line = initial
            .iter_mut()
            .find(|line| line.starts_with(&format!("{{\"{name}\"")))
            .unwrap();
        let mut json: Json = serde_json::from_str(line).unwrap();
        edit(&mut json[name]);
        *line = json.to_string();
    }

    /// Changes the windows of the first state.
    fn edit_windows(&self, edit: impl FnOnce(&mut Vec<Json>)) {
        self.edit("WindowsChanged", |payload| {
            edit(payload["windows"].as_array_mut().unwrap());
        });
    }

    fn set_initial(&self, lines: Vec<String>) {
        *self.initial.lock().unwrap_or_else(PoisonError::into_inner) = lines;
    }

    fn all_requests(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn requests(&self, request: &str) -> usize {
        self.all_requests()
            .iter()
            .filter(|logged| *logged == request)
            .count()
    }

    /// The commands received, in order.
    fn actions(&self) -> Vec<String> {
        self.all_requests()
            .into_iter()
            .filter(|request| request.starts_with("{\"Action\""))
            .collect()
    }

    /// Waits until `count` commands were received, and returns them.
    async fn actions_after(&self, count: usize) -> Vec<String> {
        timeout(PATIENCE, async {
            while self.actions().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{count} commands weren't received: {:?}", self.actions()));
        self.actions()
    }

    /// Waits until `count` event connections are subscribed.
    async fn wait_for_events(&self, count: usize) {
        timeout(PATIENCE, async {
            while self.event_connections.load(Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the service didn't connect to the event stream");
    }
}

type Shared = (
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<std::collections::HashMap<&'static str, String>>>,
    Arc<Mutex<Vec<String>>>,
    broadcast::Sender<Push>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
);

async fn serve(stream: UnixStream, shared: Shared) {
    let (initial, replies, log, events, request_connections, event_connections) = shared;
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    let mut first = true;
    loop {
        request.clear();
        if reader.read_line(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
        let request = request.trim_end().to_owned();
        if first && request == "\"EventStream\"" {
            // subscribed before it is counted, so no line pushed after the count is lost
            let receiver = events.subscribe();
            event_connections.fetch_add(1, Ordering::SeqCst);
            let state = initial
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .join("\n");
            let stream = reader.get_mut();
            stream
                .write_all(format!("{state}\n").as_bytes())
                .await
                .unwrap_or_default();
            send_events(reader.into_inner(), receiver).await;
            return;
        }
        if first {
            request_connections.fetch_add(1, Ordering::SeqCst);
            first = false;
        }
        log.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        let kind = match request.as_str() {
            "\"Version\"" => "Version",
            "\"Outputs\"" => "Outputs",
            action if action.starts_with("{\"Action\"") => "Action",
            _ => "",
        };
        let reply = replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(kind)
            .cloned()
            .unwrap_or_else(|| "{\"Err\":\"error parsing request\"}\n".to_owned());
        // the service may have gone away, which a test checks through its availability
        reader
            .get_mut()
            .write_all(reply.as_bytes())
            .await
            .unwrap_or_default();
    }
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

/// The running service.
struct Started {
    running: Running<Niri>,
}

impl Started {
    /// A window reads the windows and the workspaces; returns once the service took that in.
    async fn read_windows(&mut self) {
        self.running.mailbox.demand(reading());
        self.running.mailbox.settled().await;
    }

    async fn shutdown(self) {
        self.running.shutdown().await;
    }

    /// The state the service published last.
    fn state(&self) -> CompositorState {
        self.running.snapshot.borrow().value.compositor.clone()
    }

    fn niri(&self) -> NiriView {
        self.running.snapshot.borrow().value.niri.clone()
    }

    /// Waits until the state passes `check`.
    async fn until(&mut self, check: impl Fn(&CompositorState) -> bool) -> CompositorState {
        let snapshot = until(&mut self.running.snapshot, |snapshot| {
            check(&snapshot.value.compositor)
        })
        .await;
        snapshot.value.compositor.clone()
    }

    async fn until_niri(&mut self, check: impl Fn(&NiriView) -> bool) -> NiriView {
        let snapshot = until(&mut self.running.snapshot, |snapshot| {
            check(&snapshot.value.niri)
        })
        .await;
        snapshot.value.niri.clone()
    }

    /// Nothing is published for a long while.
    async fn stays_quiet(&mut self) {
        self.running.mailbox.settled().await;
        assert!(
            timeout(A_DAY, self.running.snapshot.changed())
                .await
                .is_err(),
            "the state changed"
        );
    }
}

impl std::ops::Deref for Started {
    type Target = Running<Niri>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl std::ops::DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

fn config(fake: &FakeNiri) -> NiriConfig {
    NiriConfig::new(Some(fake.socket.clone())).with_xkb_registry(xkb_registry())
}

/// The registry the layouts are named through, so the tests don't depend on the machine's.
fn xkb_registry() -> Registry {
    Registry::parse(
        "<layoutList>\
         <layout><configItem><name>us</name><description>English (US)</description></configItem></layout>\
         <layout><configItem><name>de</name><description>German</description></configItem></layout>\
         </layoutList>",
    )
}

/// What a window that shows the windows reads.
fn reading() -> DemandOf<Niri> {
    Demand::default()
        .read(compositor::CompositorView::WINDOWS)
        .read(compositor::CompositorView::WORKSPACES)
}

/// The service, available and connected to the stream, with a window reading the windows and the
/// first state read.
async fn started(fake: &FakeNiri) -> Started {
    let mut running = started_unread(fake).await;
    running.read_windows().await;
    running.snapshot.borrow_and_update();
    running
}

/// As [`started`], with no window reading the windows.
async fn started_unread(fake: &FakeNiri) -> Started {
    let mut running = Started {
        running: Running::start(config(fake)),
    };
    running.until_available().await;
    fake.wait_for_events(1).await;
    running.snapshot.borrow_and_update();
    running
}

fn window<'a>(state: &'a CompositorState, id: &str) -> &'a Window {
    state
        .windows
        .iter()
        .find(|window| window.id.0 == id)
        .unwrap_or_else(|| panic!("no window {id} among {:?}", window_ids(state)))
}

fn window_ids(state: &CompositorState) -> Vec<&str> {
    state.windows.iter().map(|w| w.id.0.as_str()).collect()
}

fn workspace<'a>(state: &'a CompositorState, id: &str) -> &'a compositor::Workspace {
    state
        .workspaces
        .iter()
        .find(|workspace| workspace.id.0 == id)
        .unwrap_or_else(|| panic!("no workspace {id}"))
}

fn workspace_ids(state: &CompositorState) -> Vec<&str> {
    state.workspaces.iter().map(|w| w.id.0.as_str()).collect()
}

fn members<'a>(state: &'a CompositorState, workspace_id: &str) -> Vec<&'a str> {
    workspace(state, workspace_id)
        .windows
        .iter()
        .map(|id| id.0.as_str())
        .collect()
}

/// A window as niri 26.04 sends it.
fn window_json(id: u64, workspace: u64, floating: bool, position: Option<(f64, f64)>) -> Json {
    json!({
        "id": id, "title": "Alacritty", "app_id": format!("app-{id}"), "pid": 0,
        "workspace_id": workspace, "is_focused": false, "is_floating": floating,
        "is_urgent": false,
        "layout": {
            "pos_in_scrolling_layout": if floating { Json::Null } else { json!([1, 1]) },
            "tile_size": [614.0, 661.0], "window_size": [614, 661],
            "tile_pos_in_workspace_view": position,
            "window_offset_in_tile": [0.0, 0.0],
        },
    })
}

fn opened(window: &Json) -> String {
    json!({ "WindowOpenedOrChanged": { "window": window } }).to_string()
}

fn send(running: &Started, command: Command) {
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

fn layout(id: &str, name: &str) -> KeyboardLayout {
    KeyboardLayout {
        id: id.into(),
        name: name.into(),
    }
}

fn niri_window(id: u64) -> WindowId {
    WindowId(format!("niri:{id}"))
}

// the recorded scene: workspaces 1 to 3 on `winit` (2 shown and focused); windows 2 and 3 tiled
// on workspace 1 (columns 1 and 2), 4 floating on workspace 2 and focused

#[tokio::test(start_paused = true)]
async fn the_first_state_of_the_stream_is_the_state() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        let state = running.state();

        // the most recently focused first, by the focus timestamps of the first state
        assert_eq!(window_ids(&state), ["niri:4", "niri:2", "niri:3"]);
        let floating = window(&state, "niri:4");
        assert_eq!(
            (floating.x, floating.y, floating.width, floating.height),
            (66, 32, 614, 661)
        );
        assert_eq!(floating.workspace, WorkspaceId("2".into()));
        assert_eq!(floating.output, "winit");
        assert_eq!(floating.app_id, "term-c");
        assert_eq!(floating.title, "Alacritty");
        assert!(floating.focused && floating.floating && floating.visible);
        assert!(!floating.fullscreen && !floating.urgent && !floating.own);
        assert_eq!(floating.group, "niri:4");
        let tiled = window(&state, "niri:2");
        assert!(!tiled.focused && !tiled.floating);
        assert_eq!(state.windows.iter().filter(|w| w.focused).count(), 1);

        // niri sends the workspaces as 3, 2, 1
        assert_eq!(workspace_ids(&state), ["1", "2", "3"]);
        let second = workspace(&state, "2");
        assert_eq!((second.number, second.name.as_str()), (Some(2), "2"));
        assert_eq!(second.output, "winit");
        assert!(second.focused && second.visible && !second.urgent);
        assert_eq!(second.front, Some(niri_window(4)));
        assert_eq!(
            (second.x, second.y, second.width, second.height),
            (0, 0, 1276, 693)
        );
        let first = workspace(&state, "1");
        assert!(!first.focused && !first.visible);
        assert_eq!(first.front, Some(niri_window(2)));
        assert_eq!(workspace(&state, "3").front, None);
        assert_eq!(members(&state, "1"), ["niri:2", "niri:3"]);
        assert_eq!(members(&state, "2"), ["niri:4"]);
        assert_eq!(compositor::focused_output(&state).as_deref(), Some("winit"));

        assert_eq!(
            state.keyboard_layouts,
            [layout("us", "English (US)"), layout("de", "German")]
        );
        assert_eq!(state.keyboard_layout, Some(0));
        assert!(!running.niri().overview_open);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_start_reads_the_version_and_the_outputs_and_keeps_two_connections() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        assert_eq!(fake.all_requests(), [r#""Version""#, r#""Outputs""#]);
        assert_eq!(fake.request_connections.load(Ordering::SeqCst), 1);
        assert_eq!(fake.event_connections.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_silent_niri_wakes_nobody() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        let before = fake.all_requests();
        running.stays_quiet().await;
        assert_eq!(fake.all_requests(), before);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn workspaces_are_ordered_by_output_then_idx_whatever_niri_sends() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit("WorkspacesChanged", |payload| {
            let workspaces = payload["workspaces"].as_array_mut().unwrap();
            let mut other = workspaces[0].clone();
            other["id"] = 9.into();
            other["idx"] = 1.into();
            other["output"] = "HDMI-A-1".into();
            other["name"] = "web".into();
            workspaces.insert(1, other);
            workspaces.push(json!({ "id": 7, "idx": 1, "output": null }));
        });
        let running = started(&fake).await;
        let state = running.state();
        // by output name, an unplaced workspace first; idx within an output
        assert_eq!(workspace_ids(&state), ["7", "9", "1", "2", "3"]);
        let named = workspace(&state, "9");
        assert_eq!((named.name.as_str(), named.number), ("web", None));
        assert_eq!(named.output, "HDMI-A-1");
        assert_eq!(workspace(&state, "7").output, "");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn tiled_windows_have_a_size_and_no_position_until_niri_gives_one() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit_windows(|windows| {
            // tiled on the shown workspace, without a position (26.04) and with one (later)
            windows.push(window_json(5, 2, false, None));
            windows.push(window_json(6, 2, false, Some((12.4, 20.5))));
            windows.push(window_json(7, 1, false, Some((1.0, 2.0))));
        });
        let running = started(&fake).await;
        let state = running.state();
        let unplaced = window(&state, "niri:5");
        assert_eq!(
            (unplaced.x, unplaced.y, unplaced.width, unplaced.height),
            (0, 0, 614, 661)
        );
        assert!(!unplaced.visible, "its place is unknown: left out");
        let placed = window(&state, "niri:6");
        assert_eq!((placed.x, placed.y), (12, 21));
        assert!(placed.visible);
        assert!(
            !window(&state, "niri:7").visible,
            "on a workspace its output doesn't show"
        );
        assert!(!window(&state, "niri:2").visible);
        assert!(window(&state, "niri:4").visible);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn floating_windows_are_above_tiled_ones_each_by_focus() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit_windows(|windows| {
            // the focus order is 4, 2, 3; all of them on workspace 2
            for window in windows.iter_mut().filter(|w| w["id"] != 4) {
                window["workspace_id"] = 2.into();
            }
            windows.push(window_json(5, 2, true, Some((0.0, 0.0))));
            windows[3]["focus_timestamp"] = json!({ "secs": 117_100, "nanos": 0 });
        });
        let running = started(&fake).await;
        let state = running.state();
        assert_eq!(window_ids(&state), ["niri:4", "niri:2", "niri:3", "niri:5"]);
        let z = |id: &str| window(&state, id).z;
        // tiled 3 (least recent), tiled 2, then floating 5 (least recent), floating 4
        assert_eq!(
            [z("niri:3"), z("niri:2"), z("niri:5"), z("niri:4")],
            [0, 1, 2, 3]
        );
        // tiled by column, then floating by focus
        assert_eq!(
            members(&state, "2"),
            ["niri:2", "niri:3", "niri:4", "niri:5"]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_without_a_listed_workspace_is_not_listed() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit_windows(|windows| {
            windows.push(window_json(5, 99, false, None));
            let mut homeless = window_json(6, 1, false, None);
            homeless["workspace_id"] = Json::Null;
            windows.push(homeless);
        });
        let running = started(&fake).await;
        assert_eq!(window_ids(&running.state()), ["niri:4", "niri:2", "niri:3"]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_new_window_that_has_the_focus_takes_it_without_a_focus_event() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.set_initial(lines("events-initial-state-empty.jsonl"));
        let mut running = started(&fake).await;
        assert_eq!(window_ids(&running.state()), Vec::<&str>::new());
        assert_eq!(workspace_ids(&running.state()), ["1"]);

        // the workspaces change as the window opens, then it opens focused
        fake.push_all(&lines("events-open-window.jsonl"));
        let state = running.until(|state| !state.windows.is_empty()).await;
        assert_eq!(workspace_ids(&state), ["1", "2"]);
        assert!(window(&state, "niri:2").focused);
        assert_eq!(workspace(&state, "1").front, Some(niri_window(2)));

        fake.push_all(&lines("events-open-second-window.jsonl"));
        let state = running.until(|state| state.windows.len() == 2).await;
        assert_eq!(window_ids(&state), ["niri:3", "niri:2"]);
        assert!(window(&state, "niri:3").focused && !window(&state, "niri:2").focused);
        assert_eq!(workspace(&state, "1").front, Some(niri_window(3)));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_focus_order_is_the_order_the_focus_events_arrive_in() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push(&[r#"{"WindowFocusChanged":{"id":3}}"#]);
        let state = running.until(|state| window(state, "niri:3").focused).await;
        assert_eq!(window_ids(&state), ["niri:3", "niri:4", "niri:2"]);
        fake.push(&[
            r#"{"WindowFocusChanged":{"id":2}}"#,
            r#"{"WindowFocusChanged":{"id":3}}"#,
        ]);
        fake.push(&[r#"{"WindowFocusChanged":{"id":2}}"#]);
        let state = running.until(|state| window(state, "niri:2").focused).await;
        assert_eq!(window_ids(&state), ["niri:2", "niri:3", "niri:4"]);
        // the timestamps of later events don't reorder anything
        fake.push(&[
            r#"{"WindowFocusTimestampChanged":{"id":4,"focus_timestamp":{"secs":999999,"nanos":0}}}"#,
            r#"{"WindowFocusChanged":{"id":null}}"#,
        ]);
        let state = running
            .until(|state| state.windows.iter().all(|w| !w.focused))
            .await;
        assert_eq!(window_ids(&state), ["niri:2", "niri:3", "niri:4"]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn closing_the_last_window_of_a_workspace_leaves_no_window_focused() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        // window 2 is the front of workspace 1, and the recorded close sends no focus to anyone
        fake.push_all(&lines("events-close-window.jsonl"));
        let state = running.until(|state| state.windows.len() == 2).await;
        assert_eq!(window_ids(&state), ["niri:4", "niri:3"]);
        assert!(state.windows.iter().all(|window| !window.focused));
        assert_eq!(workspace(&state, "1").front, None);
        assert_eq!(members(&state, "1"), ["niri:3"]);
        // a window that is gone from the order doesn't come back by a late event
        fake.push(&[
            r#"{"WindowFocusChanged":{"id":2}}"#,
            r#"{"WindowClosed":{"id":99}}"#,
        ]);
        fake.push(&[r#"{"WindowFocusChanged":{"id":3}}"#]);
        let state = running.until(|state| window(state, "niri:3").focused).await;
        assert_eq!(window_ids(&state), ["niri:3", "niri:4"]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_workspace_events_move_the_shown_and_the_focused_workspace() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push_all(&lines("events-focus-window.jsonl"));
        let state = running.until(|state| workspace(state, "1").focused).await;
        assert!(workspace(&state, "1").visible);
        assert!(!workspace(&state, "2").visible && !workspace(&state, "2").focused);
        assert_eq!(window_ids(&state)[0], "niri:3");
        assert_eq!(workspace(&state, "1").front, Some(niri_window(3)));

        fake.push_all(&lines("events-focus-workspace-by-id.jsonl"));
        let state = running.until(|state| workspace(state, "2").focused).await;
        assert!(workspace(&state, "2").visible && !workspace(&state, "1").visible);
        assert_eq!(window_ids(&state)[0], "niri:4");

        // shown without the focus: another output's workspace
        fake.push(&[r#"{"WorkspaceActivated":{"id":3,"focused":false}}"#]);
        let state = running.until(|state| workspace(state, "3").visible).await;
        assert!(workspace(&state, "2").focused, "the focus stays");
        assert!(!workspace(&state, "2").visible, "the same output shows one");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_moved_to_another_workspace_is_listed_there() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push_all(&lines("events-move-window-to-workspace.jsonl"));
        let state = running
            .until(|state| window(state, "niri:3").workspace.0 == "2")
            .await;
        assert_eq!(members(&state, "1"), ["niri:2"]);
        // tiled first, then floating
        assert_eq!(members(&state, "2"), ["niri:3", "niri:4"]);
        assert_eq!(window(&state, "niri:3").z, 0);
        assert_eq!(window(&state, "niri:4").z, 1);
        assert!(window(&state, "niri:2").focused);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_made_floating_gets_its_position_and_rises() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push(&[&opened(&window_json(3, 1, true, Some((10.0, 20.0))))]);
        let state = running
            .until(|state| window(state, "niri:3").floating)
            .await;
        assert_eq!(
            (window(&state, "niri:3").x, window(&state, "niri:3").y),
            (10, 20)
        );
        assert_eq!(members(&state, "1"), ["niri:2", "niri:3"]);
        assert!(window(&state, "niri:3").z > window(&state, "niri:2").z);
        // the layouts of windows change without the window changing
        fake.push(&[
            r#"{"WindowLayoutsChanged":{"changes":[[3,{"pos_in_scrolling_layout":null,"tile_size":[100.0,50.0],"window_size":[100,50],"tile_pos_in_workspace_view":[5.0,6.0],"window_offset_in_tile":[0.0,0.0]}],[99,{}]]}}"#,
        ]);
        let state = running
            .until(|state| window(state, "niri:3").width == 100)
            .await;
        let moved = window(&state, "niri:3");
        assert_eq!((moved.x, moved.y, moved.height), (5, 6, 50));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn urgency_reaches_the_window_and_its_workspace() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push(&[r#"{"WindowUrgencyChanged":{"id":2,"urgent":true}}"#]);
        let state = running.until(|state| window(state, "niri:2").urgent).await;
        assert!(workspace(&state, "1").urgent);
        assert!(!workspace(&state, "2").urgent);
        fake.push(&[
            r#"{"WindowUrgencyChanged":{"id":2,"urgent":false}}"#,
            r#"{"WorkspaceUrgencyChanged":{"id":3,"urgent":true}}"#,
        ]);
        let state = running.until(|state| workspace(state, "3").urgent).await;
        assert!(!window(&state, "niri:2").urgent && !workspace(&state, "1").urgent);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_active_keyboard_layout_follows_its_events() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push_all(&lines("events-switch-keyboard-layout.jsonl"));
        let state = running
            .until(|state| state.keyboard_layout == Some(1))
            .await;
        assert_eq!(state.keyboard_layouts.len(), 2);
        // a changed configuration: layouts the registry doesn't know keep their description
        fake.push(&[
            r#"{"KeyboardLayoutsChanged":{"keyboard_layouts":{"names":["German","Klingon"],"current_idx":1}}}"#,
        ]);
        let state = running
            .until(|state| {
                state.keyboard_layouts.len() == 2 && state.keyboard_layouts[1].id == "Klingon"
            })
            .await;
        assert_eq!(state.keyboard_layouts[0], layout("de", "German"));
        assert_eq!(state.keyboard_layout, Some(1));
        // an index outside the list is none
        fake.push(&[r#"{"KeyboardLayoutSwitched":{"idx":7}}"#]);
        running.until(|state| state.keyboard_layout.is_none()).await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_overview_follows_its_event() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        let lines = lines("events-overview-open-close.jsonl");
        fake.push_all(&lines[..2]);
        running.until_niri(|niri| niri.overview_open).await;
        assert!(
            running.state().windows.iter().all(|window| !window.focused),
            "the overview takes the focus from windows"
        );
        fake.push_all(&lines[2..]);
        running.until_niri(|niri| !niri.overview_open).await;
        assert!(window(&running.state(), "niri:2").focused);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_outputs_are_read_again_when_the_workspaces_or_the_config_change_and_not_otherwise() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        assert_eq!(fake.requests(r#""Outputs""#), 1);
        // events that can't change an output read nothing
        fake.push(&[
            r#"{"WorkspaceActivated":{"id":1,"focused":true}}"#,
            r#"{"WindowFocusChanged":{"id":2}}"#,
            r#"{"KeyboardLayoutSwitched":{"idx":1}}"#,
        ]);
        running.until(|state| workspace(state, "1").focused).await;
        assert_eq!(fake.requests(r#""Outputs""#), 1);

        fake.reply("Outputs", fixture("reply-outputs-scale-2.json").trim_end());
        fake.push(&[r#"{"ConfigLoaded":{"failed":false}}"#]);
        let state = running
            .until(|state| workspace(state, "1").width == 638)
            .await;
        assert_eq!(workspace(&state, "1").height, 346);
        assert_eq!(fake.requests(r#""Outputs""#), 2);

        fake.reply("Outputs", fixture("reply-outputs.json").trim_end());
        let workspaces = fixture("events-initial-state.jsonl")
            .lines()
            .nth(1)
            .unwrap()
            .to_owned();
        fake.push(&[&workspaces]);
        running
            .until(|state| workspace(state, "1").width == 1276)
            .await;
        assert_eq!(fake.requests(r#""Outputs""#), 3);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_disabled_output_has_no_area() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.reply(
            "Outputs",
            r#"{"Ok":{"Outputs":{"winit":{"name":"winit","logical":null}}}}"#,
        );
        let running = started(&fake).await;
        let first = running.state().workspaces[0].clone();
        assert_eq!((first.width, first.height), (0, 0));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn unknown_variants_fields_and_garbage_change_nothing_and_do_not_end_the_stream() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        let recorded: Json = serde_json::from_str(&lines("events-initial-state.jsonl")[2]).unwrap();
        let mut known = recorded["WindowsChanged"]["windows"][2].clone();
        known["future_field"] = json!({ "a": [1, 2] });
        known["layout"]["future"] = true.into();
        let future = opened(&known);
        fake.push(&[
            r#"{"CastsChanged":{"casts":[]}}"#,
            r#"{"CastStopped":{"stream_id":1}}"#,
            r#"{"VariantFrom2030":{"x":1}}"#,
            r#""Handled""#,
            "[1, 2]",
            "not json at all",
            "{}",
            &future,
        ]);
        // the same state: nothing is published
        running.stays_quiet().await;
        assert_eq!(window_ids(&running.state()).len(), 3);
        // and the stream still works
        fake.push(&[r#"{"WindowClosed":{"id":3}}"#]);
        running.until(|state| state.windows.len() == 2).await;
        assert_eq!(fake.event_connections.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn window_changes_publish_nothing_while_no_window_reads_the_windows() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started_unread(&fake).await;
        assert_eq!(window_ids(&running.state()), Vec::<&str>::new());
        fake.push(&[
            opened(&{
                let mut window = window_json(4, 2, false, None);
                window["title"] = json!("renamed");
                window
            })
            .as_str(),
            r#"{"WindowClosed":{"id":2}}"#,
            r#"{"WindowFocusChanged":{"id":3}}"#,
        ]);
        running.stays_quiet().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_state_is_published_only_when_it_changed() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push(&[
            // everything these say the state already has
            r#"{"WorkspaceActivated":{"id":2,"focused":true}}"#,
            r#"{"WindowFocusChanged":{"id":4}}"#,
            r#"{"WindowFocusTimestampChanged":{"id":2,"focus_timestamp":{"secs":1,"nanos":1}}}"#,
            r#"{"KeyboardLayoutSwitched":{"idx":0}}"#,
            r#"{"OverviewOpenedOrClosed":{"is_open":false}}"#,
            r#"{"WindowUrgencyChanged":{"id":2,"urgent":false}}"#,
            r#"{"WorkspaceActiveWindowChanged":{"workspace_id":2,"active_window_id":4}}"#,
            r#"{"WindowUrgencyChanged":{"id":99,"urgent":true}}"#,
        ]);
        running.stays_quiet().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_pid_of_zero_is_unknown_and_the_shells_own_is_own() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit_windows(|windows| {
            windows[0]["pid"] = std::process::id().into();
            windows[1]["pid"] = Json::Null;
            windows[2]["pid"] = (-1).into();
        });
        let running = started(&fake).await;
        let state = running.state();
        assert!(window(&state, "niri:2").own);
        assert!(!window(&state, "niri:3").own && !window(&state, "niri:4").own);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn titles_and_app_ids_are_bounded_and_missing_ones_are_empty() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.edit_windows(|windows| {
            windows[0]["title"] = format!("a\nb{}", "x".repeat(1000)).into();
            windows[1]["title"] = Json::Null;
            windows[1]["app_id"] = Json::Null;
        });
        let running = started(&fake).await;
        let state = running.state();
        let bounded = &window(&state, "niri:2").title;
        assert!(bounded.chars().count() <= 256 && !bounded.contains('\n'));
        let bare = window(&state, "niri:3");
        assert_eq!((bare.title.as_str(), bare.app_id.as_str()), ("", ""));
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_starts_in_pieces_is_available_once_it_has_the_workspaces_and_the_windows() {
    local!(async {
        let fake = FakeNiri::listening();
        let state = lines("events-initial-state.jsonl");
        fake.set_initial(state[..1].to_vec());
        let mut running = Started {
            running: Running::start(config(&fake)),
        };
        fake.wait_for_events(1).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_ne!(
            running.availability.borrow().clone(),
            Availability::Available,
            "the reply to the request isn't a state"
        );
        fake.push_all(&state[1..2]);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_ne!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        fake.push_all(&state[2..]);
        running.until_available().await;
        running.read_windows().await;
        assert_eq!(window_ids(&running.state()).len(), 3);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_sends_no_state_is_a_retry() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.set_initial(lines("events-initial-state.jsonl")[..1].to_vec());
        let mut running = Started {
            running: Running::start(config(&fake)),
        };
        let Availability::Unavailable { reason, detail } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::Restarting);
        assert!(detail.contains("EventStream"), "{detail}");
        fake.set_initial(lines("events-initial-state.jsonl"));
        running.until_available().await;
        running.shutdown().await;
    });
}

// commands

#[tokio::test(start_paused = true)]
async fn commands_are_actions_naming_the_ids_niri_reported() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        send(&running, Command::Focus(niri_window(3)));
        send(&running, Command::Close(niri_window(3)));
        send(
            &running,
            Command::ActivateWorkspace(WorkspaceId("2".into())),
        );
        send(
            &running,
            Command::MoveToWorkspace(niri_window(3), WorkspaceId("2".into())),
        );
        send(&running, Command::SetFloating(niri_window(3), true));
        send(&running, Command::SetFloating(niri_window(4), false));
        send(&running, Command::SetKeyboardLayout("de".into()));
        fake.actions_after(7).await;
        send(&running, Command::SetKeyboardLayout("us".into()));
        assert_eq!(
            fake.actions_after(8).await,
            [
                r#"{"Action":{"FocusWindow":{"id":3}}}"#,
                r#"{"Action":{"CloseWindow":{"id":3}}}"#,
                r#"{"Action":{"FocusWorkspace":{"reference":{"Id":2}}}}"#,
                r#"{"Action":{"MoveWindowToWorkspace":{"focus":false,"reference":{"Id":2},"window_id":3}}}"#,
                r#"{"Action":{"MoveWindowToFloating":{"id":3}}}"#,
                r#"{"Action":{"MoveWindowToTiling":{"id":4}}}"#,
                r#"{"Action":{"SwitchLayout":{"layout":{"Index":1}}}}"#,
                r#"{"Action":{"SwitchLayout":{"layout":{"Index":0}}}}"#,
            ]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_id_that_isnt_listed_and_what_niri_cannot_do_are_dropped() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        let unlisted = [
            Command::Focus(niri_window(99)),
            Command::Focus(WindowId("sway:3".into())),
            Command::Focus(WindowId("niri:three".into())),
            Command::Close(WindowId("3".into())),
            Command::ActivateWorkspace(WorkspaceId("99".into())),
            Command::ActivateWorkspace(WorkspaceId("name:web".into())),
            Command::MoveToWorkspace(niri_window(3), WorkspaceId("99".into())),
            Command::MoveToWorkspace(niri_window(99), WorkspaceId("1".into())),
            Command::SetFloating(niri_window(99), true),
            Command::SetKeyboardLayout("fr".into()),
            // niri only toggles fullscreen
            Command::SetFullscreen(niri_window(3), true),
            Command::SetFullscreen(niri_window(3), false),
            // and has no minimize
            Command::SetMinimized(niri_window(3), true),
        ];
        for command in unlisted {
            send(&running, command);
        }
        send(&running, Command::Close(niri_window(2)));
        assert_eq!(
            fake.actions_after(1).await,
            [r#"{"Action":{"CloseWindow":{"id":2}}}"#]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_window_that_closed_is_no_longer_a_target() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.push(&[r#"{"WindowClosed":{"id":3}}"#]);
        running.until(|state| state.windows.len() == 2).await;
        send(&running, Command::Focus(niri_window(3)));
        send(&running, Command::Focus(niri_window(2)));
        assert_eq!(
            fake.actions_after(1).await,
            [r#"{"Action":{"FocusWindow":{"id":2}}}"#]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_command_niri_refuses_is_logged_and_the_run_goes_on() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.reply("Action", r#"{"Err":"window not found"}"#);
        let running = started(&fake).await;
        send(&running, Command::Close(niri_window(2)));
        fake.actions_after(1).await;
        // a reply that isn't a reply doesn't end it either
        fake.reply("Action", "unintelligible");
        send(&running, Command::Close(niri_window(3)));
        fake.actions_after(2).await;
        running.mailbox.settled().await;
        assert_eq!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        assert_eq!(fake.request_connections.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_overview_is_opened_and_closed() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        // a setter's newer value replaces one that wasn't sent yet: one at a time
        running.mailbox.act(SetOverviewOpen { open: true });
        fake.actions_after(1).await;
        running.mailbox.act(SetOverviewOpen { open: false });
        assert_eq!(
            fake.actions_after(2).await,
            [
                r#"{"Action":{"OpenOverview":{}}}"#,
                r#"{"Action":{"CloseOverview":{}}}"#
            ]
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn action_sends_one_json_object_and_refuses_everything_else() {
    local!(async {
        let fake = FakeNiri::listening();
        let running = started(&fake).await;
        for text in [
            "OpenOverview",
            r#""OpenOverview""#,
            "[]",
            "",
            "{",
            r#"{"OpenOverview":{}} {"Quit":{"skip_confirmation":true}}"#,
            "{\"OpenOverview\":{}}\n\"EventStream\"",
        ] {
            running.mailbox.act(Action { json: text.into() });
        }
        running.mailbox.act(Action {
            json: "{\n \"Spawn\": { \"command\": [\"foot\", \"-e\", \"top\"] }\n}".into(),
        });
        running.mailbox.act(Action {
            json: r#"{"FocusWindowPrevious":{}}"#.into(),
        });
        // nothing but the two objects reached niri, each on one line
        assert_eq!(
            fake.actions_after(2).await,
            [
                r#"{"Action":{"Spawn":{"command":["foot","-e","top"]}}}"#,
                r#"{"Action":{"FocusWindowPrevious":{}}}"#
            ]
        );
        running.mailbox.settled().await;
        assert_eq!(fake.all_requests().len(), 4, "{:?}", fake.all_requests());
        assert_eq!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        running.shutdown().await;
    });
}

// versions and recovery

#[tokio::test(start_paused = true)]
async fn a_niri_before_25_08_is_not_supported_and_stays_so() {
    local!(async {
        for version in ["25.05", "25.02.1 (abc)", "0.1.10", "unknown", "", "25"] {
            let fake = FakeNiri::listening();
            fake.reply("Version", &format!(r#"{{"Ok":{{"Version":"{version}"}}}}"#));
            let mut running = Started {
                running: Running::start(config(&fake)),
            };
            let Availability::Unavailable { reason, detail } = running.until_unavailable().await
            else {
                panic!("available");
            };
            assert_eq!(reason, UnavailableReason::NotSupported, "{version}");
            assert!(detail.contains("25.08"), "{detail}");
            assert_eq!(
                fake.event_connections.load(Ordering::SeqCst),
                0,
                "{version}"
            );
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
async fn niri_25_08_and_later_are_supported() {
    local!(async {
        for version in [
            "25.08",
            "25.08.0-dev",
            "25.11.1",
            "26.04 (Nixpkgs)",
            "30.01",
        ] {
            let fake = FakeNiri::listening();
            fake.reply("Version", &format!(r#"{{"Ok":{{"Version":"{version}"}}}}"#));
            let running = started(&fake).await;
            assert_eq!(window_ids(&running.state()).len(), 3, "{version}");
            running.shutdown().await;
        }
    });
}

#[tokio::test(start_paused = true)]
async fn a_missing_socket_is_unavailable_until_niri_is_there() {
    local!(async {
        let mut fake = FakeNiri::new();
        let mut running = Started {
            running: Running::start(config(&fake)),
        };
        let Availability::Unavailable { reason, .. } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::NotRunning);
        fake.listen();
        running.until_available().await;
        running.read_windows().await;
        assert_eq!(window_ids(&running.state()).len(), 3);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn niri_exiting_ends_the_run_and_its_return_starts_another() {
    local!(async {
        let mut fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.exit();
        running.until_unavailable().await;
        assert_eq!(
            running.state().windows.len(),
            3,
            "the last state stays while unavailable"
        );
        fake.edit_windows(|windows| windows.truncate(2));
        fake.listen();
        running.until_available().await;
        running.until(|state| state.windows.len() == 2).await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_closed_event_connection_is_retried() {
    local!(async {
        let fake = FakeNiri::listening();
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
async fn an_event_that_cannot_be_read_restarts_the_run_from_the_whole_state() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        fake.edit_windows(|windows| windows.truncate(2));
        fake.push(&[r#"{"WorkspacesChanged":{"workspaces":"none"}}"#]);
        let Availability::Unavailable { reason, detail } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::Restarting);
        assert!(
            detail.contains("parsing niri's reply to `EventStream`"),
            "{detail}"
        );
        running.until_available().await;
        running.until(|state| state.windows.len() == 2).await;
        assert_eq!(fake.event_connections.load(Ordering::SeqCst), 2);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_reply_that_isnt_json_is_a_retry_not_a_panic() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.reply("Outputs", "unknown request");
        let mut running = Started {
            running: Running::start(config(&fake)),
        };
        let Availability::Unavailable { reason, detail } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::Restarting);
        assert!(
            detail.contains("parsing niri's reply to `Outputs`"),
            "{detail}"
        );
        // and recovers once it answers properly
        fake.reply("Outputs", fixture("reply-outputs.json").trim_end());
        running.until_available().await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn an_error_for_a_read_is_a_retry() {
    local!(async {
        let fake = FakeNiri::listening();
        fake.reply("Outputs", r#"{"Err":"busy"}"#);
        let mut running = Started {
            running: Running::start(config(&fake)),
        };
        let Availability::Unavailable { reason, detail } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::Restarting);
        assert!(detail.contains("busy"), "{detail}");
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn without_a_socket_the_service_is_not_configured() {
    local!(async {
        let mut running = Running::<Niri>::start(NiriConfig::new(None));
        let Availability::Unavailable { reason, .. } = running.until_unavailable().await else {
            panic!("available");
        };
        assert_eq!(reason, UnavailableReason::NotConfigured);
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err()
        );
        assert!(!NiriConfig::new(None).in_session());
        assert!(NiriConfig::new(Some("/run/niri.sock".into())).in_session());
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_niri_ends_when_the_socket_exists_and_never_when_its_directory_is_gone() {
    local!(async {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("niri.sock");
        let config = NiriConfig::new(Some(socket.clone()));
        let cause = atria_niri::Error::Closed;
        let wait_for = |config: &NiriConfig| {
            <Niri as Service>::retry_when(config, &cause)
                .into_wait()
                .unwrap()
        };
        let mut waiting = wait_for(&config);
        assert!(timeout(Duration::from_secs(1), &mut waiting).await.is_err());
        let _listener = UnixListener::bind(&socket).unwrap();
        timeout(PATIENCE, waiting).await.unwrap().unwrap();

        let gone = NiriConfig::new(Some(dir.path().join("gone/niri.sock")));
        assert!(
            timeout(A_DAY, wait_for(&gone)).await.is_err(),
            "a socket's directory that isn't there doesn't come back"
        );
    });
}

#[tokio::test(start_paused = true)]
async fn a_vanished_instance_is_waited_for_without_a_retry_loop() {
    local!(async {
        let mut fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        let directory = fake.socket.parent().unwrap().to_owned();
        fake.exit();
        std::fs::remove_dir(&directory).unwrap();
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

// the globals

#[test]
fn the_service_declares_the_compositor_global_the_runtime_needs() {
    let definition = Niri::definition();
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
        global("Niri").needed,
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
        // the Niri global alone: Compositor's file lives in its own crate
        &atria_core::definition::Definition::new("niri")
            .global(Niri::definition().globals.remove(0)),
        &dir,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[tokio::test(start_paused = true)]
async fn the_globals_show_the_state_and_name_the_focused_output() {
    local!(async {
        let fake = FakeNiri::listening();
        let mut running = started(&fake).await;
        let state = (*running.running.snapshot.borrow().value).clone();
        let definition = Niri::definition();
        let niri = &definition.globals[0];
        assert_eq!(niri.name, "Niri");
        assert_eq!(
            Properties::of(niri, Some(&state)).get("overview-open"),
            Some(&Value::Bool(false))
        );
        let compositor = &definition.globals[1];
        let shown = Properties::of(compositor, Some(&state));
        let Some(Value::List(windows)) = shown.get("windows") else {
            panic!("no windows");
        };
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].field("id"), Some(&Value::from("niri:4")));
        let Some(Value::List(workspaces)) = shown.get("workspaces") else {
            panic!("no workspaces");
        };
        assert_eq!(workspaces.len(), 3);
        assert_eq!(
            compositor.focused_output(&state).as_deref(),
            Some("winit"),
            "the output of the focused workspace"
        );

        fake.push(&[r#"{"OverviewOpenedOrClosed":{"is_open":true}}"#]);
        running.until_niri(|niri| niri.overview_open).await;
        let state = (*running.running.snapshot.borrow().value).clone();
        assert_eq!(
            Properties::of(niri, Some(&state)).get("overview-open"),
            Some(&Value::Bool(true))
        );
        running.shutdown().await;
    });
}
