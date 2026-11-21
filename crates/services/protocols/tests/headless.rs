//! The protocols service against the real sway of a headless session (docs/testing.md, "Headless
//! session"). Ignored by default; run it inside a session:
//!
//! ```text
//! headless -n NAME run cargo test -p atria-protocols --test headless -- --ignored --nocapture
//! ```
//!
//! It refuses to run anywhere else: the socket comes from the session's own record of it, never
//! from `WAYLAND_DISPLAY`, and its key press is the end-to-end kit's virtual keyboard. The windows it opens are its own, small `xdg_toplevel` clients.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::time::Duration;

use atria_core::actor::SnapshotOf;
use atria_core::definition::AttemptValue;
use atria_core::definition::Length;
use atria_core::spawn_blocking;
use atria_e2e::Session;
use atria_protocols::view::capture::{self, PreviewEvery};
use atria_protocols::view::outputs;
use atria_protocols::{
    CaptureFailureReason, CaptureTarget, ClipboardKind, ClipboardState, EntryId, Head,
    InputMethodPolicy, OutputChange, OutputFailureReason, OutputId, OutputStatus, OutputsState,
    Protocols, ProtocolsConfig, Region, StillStatus, Text, Toplevel, ToplevelId, ToplevelsState,
    WorkspaceId,
};
use atria_test_support::until as until_snapshot;
use fake::{Command, Commands, Started, until};
use tokio::task::LocalSet;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(10);

fn window<'a>(state: &'a ToplevelsState, title: &str) -> Option<&'a Toplevel> {
    state.toplevels.iter().find(|window| window.title == title)
}

/// The service under test and the session it runs in.
struct Running {
    display: PathBuf,
    started: Started,
}

impl std::ops::Deref for Running {
    type Target = Started;

    fn deref(&self) -> &Started {
        &self.started
    }
}

impl std::ops::DerefMut for Running {
    fn deref_mut(&mut self) -> &mut Started {
        &mut self.started
    }
}

impl Running {
    async fn start(display: PathBuf) -> Self {
        let started = fake::start(&display).await;
        Self { display, started }
    }
}

/// Asks the compositor to close the window titled `title` and waits until it is gone.
async fn close_window(running: &mut Running, title: &str) {
    let id = window(&running.states.toplevels.get(), title)
        .unwrap_or_else(|| panic!("no window {title}"))
        .id
        .clone();
    running.commands.send(Command::Close(id));
    until(&mut running.states.toplevels, |state| {
        window(state, title).is_none()
    })
    .await;
}

async fn check_windows(running: &mut Running, session: &Session) {
    until(&mut running.states.toplevels, |state| {
        state.supported == Some(true)
    })
    .await;

    // the window opened last is activated and first
    let _first = session.open_window_as("atria-protocols-test", "protocols one");
    let state = until(&mut running.states.toplevels, |state| {
        window(state, "protocols one").is_some()
    })
    .await;
    let one = window(&state, "protocols one").unwrap();
    assert!(one.controllable, "{one:?}");
    assert_eq!(one.app_id, "atria-protocols-test");
    let one_id = one.id.clone();
    let second = session.open_window_as("atria-protocols-test", "protocols two");
    let state = until(&mut running.states.toplevels, |state| {
        window(state, "protocols two").is_some_and(|window| window.activated)
    })
    .await;
    let two_id = window(&state, "protocols two").unwrap().id.clone();
    assert_eq!(
        state.toplevels.first().map(|window| &window.id),
        Some(&two_id)
    );
    assert!(window(&state, "protocols one").is_some_and(|window| !window.activated));

    // activating the first brings it to the front
    running.commands.send(Command::Activate(one_id.clone()));
    let state = until(&mut running.states.toplevels, |state| {
        state
            .toplevels
            .first()
            .is_some_and(|window| window.id == one_id && window.activated)
    })
    .await;
    println!("after activating one:\n{state:#?}");

    // an unknown id changes nothing and breaks nothing
    running
        .commands
        .send(Command::Activate(ToplevelId("no such window".into())));

    running.commands.send(Command::Close(two_id.clone()));
    let state = until(&mut running.states.toplevels, |state| {
        window(state, "protocols two").is_none()
    })
    .await;
    assert!(window(&state, "protocols one").is_some());
    timeout(PATIENCE, async {
        while !second.closed() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the window was asked to close");

    close_window(running, "protocols one").await;
}

async fn check_workspaces(running: &mut Running, session: &Session) {
    let state = until(&mut running.states.workspaces, |state| {
        state.supported == Some(true) && state.workspaces.iter().any(|workspace| workspace.active)
    })
    .await;
    println!("workspaces at start:\n{state:#?}");
    assert!(state.workspaces.iter().any(|workspace| {
        workspace
            .output
            .as_deref()
            .is_some_and(|output| output.starts_with("HEADLESS-"))
    }));
    let original = state
        .workspaces
        .iter()
        .find(|workspace| workspace.active)
        .unwrap()
        .id
        .clone();

    // a window keeps the original workspace once another is shown; it maps on its own thread, and
    // one that maps after the switch lands on the new workspace
    let _keeper = session.open_window_as("atria-protocols-test", "protocols keeper");
    until(&mut running.states.toplevels, |state| {
        window(state, "protocols keeper").is_some()
    })
    .await;
    session.swaymsg(&["workspace", "atria-protocols"]);
    let state = until(&mut running.states.workspaces, |state| {
        state
            .workspaces
            .iter()
            .any(|workspace| workspace.name == "atria-protocols" && workspace.active)
    })
    .await;
    println!("after switching:\n{state:#?}");

    running
        .commands
        .send(Command::ActivateWorkspace(original.clone()));
    until(&mut running.states.workspaces, |state| {
        state
            .workspaces
            .iter()
            .any(|workspace| workspace.id == original && workspace.active)
    })
    .await;
    running
        .commands
        .send(Command::ActivateWorkspace(WorkspaceId(
            "no such workspace".into(),
        )));
    close_window(running, "protocols keeper").await;
}

async fn check_idle(running: &mut Running, session: &Session) {
    let idle = &mut running.states.idle;
    // the session has no input, so the user is idle after the timeout, and back after a key
    let state = until(idle, |state| {
        state.supported == Some(true)
            && !state.timeouts.is_empty()
            && state.timeouts.iter().all(|row| row.idle)
    })
    .await;
    println!("idle:\n{state:#?}");
    session.keyboard().key("Shift_L");
    until(idle, |state| state.timeouts.iter().all(|row| !row.idle)).await;
}

/// The session's compositor has one selection, and test threads run at once: every test that
/// copies holds this for its whole run, so none sees another's selection.
static SESSION_SELECTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `wl-copy` or `wl-paste` against the session's compositor only, never the one the environment
/// names.
fn wl_clipboard(display: &Path, program: &str, args: &[&str], input: Option<&[u8]>) -> Vec<u8> {
    use std::process::Stdio;
    let mut child = Process::new(program)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("WAYLAND_DISPLAY", display)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        // wl-copy leaves a process behind that keeps the descriptors it was given: pass it none that
        // anything waits on
        .stdout(if input.is_some() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if input.is_some() {
            Stdio::null()
        } else {
            Stdio::inherit()
        })
        .spawn()
        .unwrap_or_else(|error| panic!("{program}: {error}"));
    if let Some(input) = input {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        output.status
    );
    output.stdout
}

fn texts(state: &ClipboardState) -> Vec<&str> {
    state.history.iter().map(|entry| &*entry.text.0).collect()
}

fn selected(state: &ClipboardState, wanted: &str) -> bool {
    state.selection.as_ref().is_some_and(|selection| {
        selection
            .text
            .as_ref()
            .is_some_and(|text| &*text.0 == wanted)
    })
}

async fn copy(running: &Running, args: &'static [&'static str], input: &'static [u8]) {
    let display = running.display.clone();
    spawn_blocking(move || wl_clipboard(&display, "wl-copy", args, Some(input)))
        .await
        .unwrap();
}

async fn check_clipboard(running: &mut Running) {
    let state = until(&mut running.states.clipboard, |state| {
        state.supported == Some(true)
    })
    .await;
    assert!(state.selection.is_none());

    copy(running, &[], b"hello").await;
    let state = until(&mut running.states.clipboard, |state| {
        selected(state, "hello")
    })
    .await;
    let selection = state.selection.unwrap();
    assert_eq!(selection.kind, ClipboardKind::Text);
    assert_eq!(selection.size, Some(5));
    assert!(
        selection
            .mime_types
            .0
            .iter()
            .any(|mime| mime.starts_with("text/plain"))
    );
    // a state that is printed leaves the text out
    assert!(!format!("{selection:?}").contains("hello"));

    copy(running, &[], b"world").await;
    until(&mut running.states.clipboard, |state| {
        texts(state) == ["world", "hello"]
    })
    .await;
    // a copy that is in the history already moves to the front
    copy(running, &[], b"hello").await;
    let state = until(&mut running.states.clipboard, |state| {
        texts(state) == ["hello", "world"]
    })
    .await;

    // a quota evicts the oldest unpinned text, and a pin survives it
    let world = state.history[1].id;
    running.commands.send(Command::PinEntry {
        id: world,
        pinned: true,
    });
    running.commands.send(Command::SetHistoryQuota(10));
    copy(running, &[], b"third").await;
    until(&mut running.states.clipboard, |state| {
        texts(state) == ["third", "hello", "world"]
    })
    .await;
    copy(running, &[], b"fourth").await;
    let state = until(&mut running.states.clipboard, |state| {
        texts(state) == ["fourth", "world"]
    })
    .await;
    assert!(state.history[1].pinned);

    // an image is counted, and kept as formats and size only
    copy(running, &["--type", "image/png"], &[7_u8; 1000]).await;
    let state = until(&mut running.states.clipboard, |state| {
        (state.history.first()).is_some_and(|entry| entry.kind == ClipboardKind::Image)
    })
    .await;
    assert_eq!(state.history[0].size, 1000);
    assert_eq!(&*state.history[0].text.0, "");

    // a password manager's copy is neither read nor kept
    let kept = state.history.len();
    copy(running, &["--sensitive"], b"hunter2").await;
    let state = until(&mut running.states.clipboard, |state| {
        (state.selection.as_ref()).is_some_and(|selection| selection.kind == ClipboardKind::Secret)
    })
    .await;
    assert_eq!(state.history.len(), kept);
    assert!(state.selection.unwrap().text.is_none());

    check_clipboard_setting(running).await;
}

async fn check_clipboard_setting(running: &mut Running) {
    // setting the selection: another client reads what the service serves
    running
        .commands
        .send(Command::SetClipboardText(Text("from the shell".into())));
    until(&mut running.states.clipboard, |state| {
        selected(state, "from the shell")
    })
    .await;
    let display = running.display.clone();
    let pasted =
        spawn_blocking(move || wl_clipboard(&display, "wl-paste", &["--no-newline"], None))
            .await
            .unwrap();
    assert_eq!(pasted, b"from the shell");

    // a history entry copied again (the shell's own text replaced the selection)
    let third = running
        .states
        .clipboard
        .get()
        .history
        .iter()
        .find(|entry| &*entry.text.0 == "fourth")
        .unwrap()
        .id;
    running.commands.send(Command::CopyEntry(third));
    until(&mut running.states.clipboard, |state| {
        selected(state, "fourth")
    })
    .await;

    running
        .commands
        .send(Command::RemoveEntry(EntryId(u64::MAX)));
    running.commands.send(Command::ClearHistory);
    let state = until(&mut running.states.clipboard, |state| {
        state.history.len() == 1
    })
    .await;
    assert!(state.history[0].pinned, "only the pin is left");

    // nothing wants the history: it is dropped, and the selection stays
    running.commands.send(Command::WantClipboardHistory(false));
    until(&mut running.states.clipboard, |state| {
        state.history.is_empty()
    })
    .await;
    copy(running, &["--clear"], b"").await;
}

fn output_target(name: &str) -> CaptureTarget {
    CaptureTarget::Output(OutputId(name.into()))
}

/// The first output's name and the size of its current mode.
fn first_output(state: &OutputsState) -> (String, u32, u32) {
    let head = state.heads.iter().find(|head| head.enabled).unwrap();
    let mode = head
        .modes
        .iter()
        .find(|mode| Some(&mode.id) == head.current_mode.as_ref());
    let mode = mode.unwrap();
    (head.id.0.clone(), mode.width, mode.height)
}

/// Reads a PNG file: its size and pixels as straight RGBA.
fn read_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).expect("its pixels");
    (info.width, info.height, pixels)
}

#[expect(
    clippy::too_many_lines,
    reason = "one scenario on one compositor, step by step"
)]
async fn check_capture(running: &mut Running, session: &Session) {
    use std::os::unix::fs::PermissionsExt as _;

    let outputs = until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
    let (name, width, height) = first_output(&outputs);
    let _windows = session.open_window_as("atria-protocols-test", "capture window");
    let state = until(&mut running.states.toplevels, |state| {
        window(state, "capture window").is_some()
    })
    .await;
    let window_id = window(&state, "capture window").unwrap().id.clone();
    let directory = tempfile::tempdir().expect("a directory for the files");

    // nothing is captured while nothing is wanted: no frames
    assert!(
        running.states.capture.get().previews.is_empty()
            && running.states.capture.get().still.is_none()
    );

    // the still: the output at its full resolution, then a window
    running.commands.send(Command::WantStill(true));
    running
        .commands
        .send(Command::CaptureStill(output_target(&name)));
    let state = until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready
    })
    .await;
    assert_eq!(state.supported, Some(true));
    assert!(state.toplevels_supported);
    let still = state.still.clone().unwrap();
    assert_eq!((still.width(), still.height()), (width, height));
    // a state that is printed leaves the pixels out
    assert!(format!("{state:?}").len() < 1000);

    running
        .commands
        .send(Command::CaptureStill(CaptureTarget::Toplevel(window_id)));
    let state = until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready
            && state
                .still
                .as_ref()
                .is_some_and(|still| still.width() != width)
    })
    .await;
    let window_still = state.still.unwrap();
    println!(
        "window still: {}x{}",
        window_still.width(),
        window_still.height()
    );

    // saved as a PNG, readable by its owner only, whole and by region
    let path = directory.path().join("shot.png");
    running.commands.send(Command::SaveStill {
        path: path.clone(),
        region: None,
    });
    assert_eq!(
        running.ended::<capture::Save>("Capture").await,
        AttemptValue::DONE
    );
    let state = running.states.capture.get();
    assert_eq!(state.saved.as_deref(), Some(path.as_path()));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (png_width, png_height, _) = read_png(&std::fs::read(&path).unwrap());
    assert_eq!(
        (png_width, png_height),
        (window_still.width(), window_still.height())
    );

    running.commands.send(Command::SaveStill {
        path: path.clone(),
        region: Some(Region {
            x: 1,
            y: 2,
            width: 5,
            height: 4,
        }),
    });
    assert_eq!(
        running.ended::<capture::Save>("Capture").await,
        AttemptValue::DONE
    );
    let (png_width, png_height, _) = read_png(&std::fs::read(&path).unwrap());
    assert_eq!((png_width, png_height), (5, 4));

    // missing directories on the way are created
    let nested = directory.path().join("new directory").join("x.png");
    running.commands.send(Command::SaveStill {
        path: nested.clone(),
        region: None,
    });
    assert_eq!(
        running.ended::<capture::Save>("Capture").await,
        AttemptValue::DONE
    );
    assert!(nested.is_file());
    assert_eq!(
        running.states.capture.get().saved.as_deref(),
        Some(nested.as_path())
    );

    // a path that can't be written fails with a reason that names it, and the still stays
    std::fs::write(directory.path().join("a file"), b"").unwrap();
    running.commands.send(Command::SaveStill {
        path: directory.path().join("a file").join("x.png"),
        region: None,
    });
    let failed = running.ended::<capture::Save>("Capture").await;
    assert_eq!(
        failed
            .failure::<CaptureFailureReason>()
            .map(|failure| failure.reason),
        Some(CaptureFailureReason::Write)
    );
    assert!(
        failed
            .failed
            .as_ref()
            .is_some_and(|failure| failure.detail.contains("a file")),
        "{failed:?}"
    );
    assert!(running.states.capture.get().still.is_some());

    // on the clipboard: another client reads the PNG the service serves
    running.commands.send(Command::CopyStill { region: None });
    assert_eq!(
        running.ended::<capture::Copy>("Capture").await,
        AttemptValue::DONE
    );
    let display = running.display.clone();
    let pasted =
        spawn_blocking(move || wl_clipboard(&display, "wl-paste", &["--type", "image/png"], None))
            .await
            .unwrap();
    let (pasted_width, pasted_height, _) = read_png(&pasted);
    assert_eq!(
        (pasted_width, pasted_height),
        (window_still.width(), window_still.height())
    );

    // a source that doesn't exist fails after a while
    running
        .commands
        .send(Command::CaptureStill(output_target("NOPE-1")));
    let failed = running.ended::<capture::Capture>("Capture").await;
    assert_eq!(
        failed
            .failure::<CaptureFailureReason>()
            .map(|failure| failure.reason),
        Some(CaptureFailureReason::NotFound)
    );
    assert_eq!(
        failed
            .failed
            .as_ref()
            .map(|failure| failure.detail.as_str()),
        Some("no such output or window")
    );

    // previews are the answers of asks: both targets, scaled to fit, no faster than asked
    let every = Duration::from_millis(200);
    running.commands.send(Command::SetPreviewSize {
        width: 160,
        height: 160,
    });
    running
        .commands
        .send(Command::WantPreviewInterval(Some(every)));
    let window_id = window(&running.states.toplevels.get(), "capture window")
        .unwrap()
        .id
        .clone();
    let ask = |target: CaptureTarget| PreviewEvery {
        target: fake::target_ref(&target),
        width: Length(160.0),
        height: Length(160.0),
        interval: every,
        window_scale: 1.0,
    };
    let output_ask = ask(output_target(&name));
    let window_ask = ask(CaptureTarget::Toplevel(window_id.clone()));
    running.commands.send(Command::WantPreviews(vec![
        output_target(&name),
        CaptureTarget::Toplevel(window_id.clone()),
    ]));
    let snapshot = until_snapshot(&mut running.snapshot, |snapshot| {
        has_picture(snapshot, &output_ask) && has_picture(snapshot, &window_ask)
    })
    .await;
    let output_pixels = picture(&snapshot, &output_ask).unwrap();
    assert_eq!(output_pixels.width(), 160);
    assert_eq!(output_pixels.height(), 160 * height / width);
    assert!(picture(&snapshot, &window_ask).unwrap().width() <= 160);

    // a still of the same output while previews run is just another job
    running
        .commands
        .send(Command::CaptureStill(output_target(&name)));
    until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready
            && state
                .still
                .as_ref()
                .is_some_and(|still| still.width() == width)
    })
    .await;

    // a window that opens is previewed once it is named
    let _second = session.open_window_as("atria-protocols-test", "capture second");
    let state = until(&mut running.states.toplevels, |state| {
        window(state, "capture second").is_some()
    })
    .await;
    let second = CaptureTarget::Toplevel(window(&state, "capture second").unwrap().id.clone());
    let second_ask = ask(second.clone());
    running.commands.send(Command::WantPreviews(vec![
        output_target(&name),
        CaptureTarget::Toplevel(window_id.clone()),
        second,
    ]));
    until_snapshot(&mut running.snapshot, |snapshot| {
        has_picture(snapshot, &second_ask)
    })
    .await;

    // nothing wants them: previews and still are dropped, and the window's output stays quiet
    running.commands.send(Command::WantPreviews(Vec::new()));
    running.commands.send(Command::WantStill(false));
    let state = until(&mut running.states.capture, |state| {
        state.previews.is_empty() && state.still.is_none()
    })
    .await;
    assert!(state.still.is_none());
    assert_eq!(state.status, StillStatus::Idle);
    close_window(running, "capture window").await;
    close_window(running, "capture second").await;
}

/// With nothing wanted: a copy is still pasteable after the demand ended, until another client
/// copies; and a still requested before anything wants it is taken and held until discarded, or
/// until the window that wanted it doesn't.
async fn check_outliving_demand(running: &mut Running) {
    let display = running.display.clone();
    let paste = |args: &'static [&'static str]| {
        let display = display.clone();
        async move {
            spawn_blocking(move || wl_clipboard(&display, "wl-paste", args, None))
                .await
                .unwrap()
        }
    };

    // a text the shell set
    running.commands.send(Command::WantClipboard(true));
    until(&mut running.states.clipboard, |state| {
        state.supported == Some(true)
    })
    .await;
    running
        .commands
        .send(Command::SetClipboardText(Text("kept".into())));
    until(&mut running.states.clipboard, |state| {
        selected(state, "kept")
    })
    .await;
    running.commands.send(Command::WantClipboard(false));
    until(&mut running.states.clipboard, |state| {
        state.selection.is_none()
    })
    .await;
    assert_eq!(paste(&["--no-newline"]).await, b"kept");

    // a still requested before anything wants it, copied, and the demand ended
    running.commands.send(Command::WantOutputs(true));
    let outputs = until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
    running.commands.send(Command::WantOutputs(false));
    let (name, width, height) = first_output(&outputs);
    running
        .commands
        .send(Command::CaptureStill(output_target(&name)));
    let state = until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready
    })
    .await;
    assert_eq!(state.supported, Some(true));
    running.commands.send(Command::WantClipboard(true));
    until(&mut running.states.clipboard, |state| {
        state.supported == Some(true)
    })
    .await;
    running.commands.send(Command::CopyStill { region: None });
    assert_eq!(
        running.ended::<capture::Copy>("Capture").await,
        AttemptValue::DONE
    );
    running.commands.send(Command::WantClipboard(false));
    running.commands.send(Command::DiscardStill);
    until(&mut running.states.capture, |state| state.still.is_none()).await;
    until(&mut running.states.clipboard, |state| {
        state.selection.is_none()
    })
    .await;
    let (pasted_width, pasted_height, _) = read_png(&paste(&["--type", "image/png"]).await);
    assert_eq!((pasted_width, pasted_height), (width, height));

    // the window that wanted the still goes: so does a request that was waiting for it
    running
        .commands
        .send(Command::CaptureStill(output_target(&name)));
    running.commands.send(Command::WantStill(true));
    until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready
    })
    .await;
    running.commands.send(Command::WantStill(false));
    until(&mut running.states.capture, |state| state.still.is_none()).await;

    // another client takes the selection over, and the service lets it go
    copy(running, &["--clear"], b"").await;
}

fn picture<'a>(
    snapshot: &'a SnapshotOf<Protocols>,
    ask: &PreviewEvery,
) -> Option<&'a atria_core::Pixels> {
    snapshot.answer_of(ask)?.0.as_ref()
}

fn has_picture(snapshot: &SnapshotOf<Protocols>, ask: &PreviewEvery) -> bool {
    picture(snapshot, ask).is_some()
}

fn head<'a>(state: &'a OutputsState, name: &str) -> Option<&'a Head> {
    state.heads.iter().find(|head| head.id.0 == name)
}

/// A published head's size is its mode's over its scale, within a pixel: `before` is the head at
/// the start.
fn assert_size(state: &OutputsState, name: &str, before: &Head) {
    if let Some(head) = head(state, name) {
        let physical = |head: &Head| f64::from(head.width) * head.scale;
        assert!(
            (physical(head) - physical(before)).abs() <= head.scale,
            "scale {} with a mismatched size {}",
            head.scale,
            head.width
        );
    }
}

fn stage(commands: &Commands, output: &str, change: OutputChange) {
    commands.send(Command::SetOutput {
        id: OutputId(output.into()),
        change,
    });
}

async fn check_outputs(running: &mut Running, session: &Session) {
    let state = until(&mut running.states.outputs, |state| {
        state.supported == Some(true)
            && state
                .heads
                .iter()
                .all(|head| head.width > 0 || !head.enabled)
    })
    .await;
    println!("outputs:\n{state:#?}");

    // a second output, to change without touching the first; it goes when the check ends
    let _kept = session.keep_outputs();
    session.swaymsg(&["create_output"]);
    let state = until(&mut running.states.outputs, |state| {
        state.heads.len() >= 2
            && state
                .heads
                .iter()
                .all(|head| head.width > 0 || !head.enabled)
    })
    .await;
    let name = state.heads.last().unwrap().id.0.clone();
    assert!(
        state
            .heads
            .iter()
            .any(|head| head.enabled && head.id.0 != name)
    );
    let before = head(&state, &name).unwrap().clone();
    assert!(before.enabled);
    // the session's scale is whatever it was started with: change to the other one
    let (changed, original) = if (before.scale - 2.0).abs() < 0.01 {
        (1.0, before.scale)
    } else {
        (2.0, before.scale)
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a logical size of a test output fits a u32"
    )]
    let changed_size = |size: u32| (f64::from(size) * original / changed).round() as u32;

    // staged changes alone change nothing; a test says whether the compositor would take them
    stage(&running.commands, &name, OutputChange::Scale(changed));
    stage(
        &running.commands,
        &name,
        OutputChange::Position { x: 3000, y: 10 },
    );
    until(&mut running.states.outputs, |state| state.staged).await;
    running.commands.send(Command::TestOutputs);
    assert_eq!(
        running.ended::<outputs::Test>("Outputs").await,
        AttemptValue::DONE
    );
    assert_eq!(
        head(&running.states.outputs.get(), &name).unwrap().scale,
        before.scale
    );

    // applied, confirmed: it stays
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::from_secs(30),
    });
    assert_eq!(
        running.ended::<outputs::Apply>("Outputs").await,
        AttemptValue::DONE
    );
    let state = until(&mut running.states.outputs, |state| {
        // xdg-output's size follows the scale in its own event, never published ahead of it
        assert_size(state, &name, &before);
        state.status == OutputStatus::Confirming
            && head(state, &name).is_some_and(|head| (head.scale - changed).abs() < 0.01)
    })
    .await;
    let head2 = head(&state, &name).unwrap();
    assert_eq!((head2.x, head2.y), (3000, 10));
    assert_eq!(
        (head2.width, head2.height),
        (changed_size(before.width), changed_size(before.height))
    );
    assert!(!state.staged);
    running.commands.send(Command::ConfirmOutputs);
    until(&mut running.states.outputs, |state| {
        state.status == OutputStatus::Idle
    })
    .await;

    // applied, not confirmed: it is taken back
    stage(&running.commands, &name, OutputChange::Scale(original));
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::from_millis(700),
    });
    until(&mut running.states.outputs, |state| {
        state.status == OutputStatus::Confirming
    })
    .await;
    // a change not confirmed in time is taken back: that is what the outputs are, no failure
    until(&mut running.states.outputs, |state| {
        state.status == OutputStatus::Reverted
            && head(state, &name).is_some_and(|head| (head.scale - changed).abs() < 0.01)
    })
    .await;

    check_outputs_revert_and_refusals(running, &name, original, changed).await;
}

async fn check_outputs_revert_and_refusals(
    running: &mut Running,
    name: &str,
    original: f64,
    changed: f64,
) {
    // reverted on request, before the time is up
    stage(&running.commands, name, OutputChange::Scale(original));
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::from_secs(30),
    });
    until(&mut running.states.outputs, |state| {
        state.status == OutputStatus::Confirming
    })
    .await;
    running.commands.send(Command::RevertOutputs);
    until(&mut running.states.outputs, |state| {
        state.status == OutputStatus::Reverted
            && head(state, name).is_some_and(|head| (head.scale - changed).abs() < 0.01)
    })
    .await;

    // a request that can't be a configuration fails with its reason, and changes nothing
    stage(&running.commands, name, OutputChange::Scale(0.0));
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::ZERO,
    });
    let failed = running.ended::<outputs::Apply>("Outputs").await;
    assert_eq!(
        failed
            .failure::<OutputFailureReason>()
            .map(|failure| failure.reason),
        Some(OutputFailureReason::Invalid)
    );
    assert!(
        failed
            .failed
            .as_ref()
            .is_some_and(|failure| failure.detail.contains("above 0")),
        "{failed:?}"
    );
    running.commands.send(Command::DiscardOutputs);
    until(&mut running.states.outputs, |state| !state.staged).await;

    // turning the last enabled output off is refused, and the two together apply without a
    // confirmation
    for head in &running.states.outputs.get().heads {
        stage(&running.commands, &head.id.0, OutputChange::Enabled(false));
    }
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::ZERO,
    });
    let failed = running.ended::<outputs::Apply>("Outputs").await;
    assert_eq!(
        failed
            .failure::<OutputFailureReason>()
            .map(|failure| failure.reason),
        Some(OutputFailureReason::Invalid)
    );
    assert!(
        failed
            .failed
            .as_ref()
            .is_some_and(|failure| failure.detail.contains("stay on")),
        "{failed:?}"
    );
    running.commands.send(Command::DiscardOutputs);
    stage(&running.commands, name, OutputChange::Enabled(false));
    running.commands.send(Command::ApplyOutputs {
        confirm_within: Duration::ZERO,
    });
    assert_eq!(
        running.ended::<outputs::Apply>("Outputs").await,
        AttemptValue::DONE
    );
    until(&mut running.states.outputs, |state| {
        head(state, name).is_some_and(|head| !head.enabled)
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn real_sway_windows_workspaces_and_idle() {
    LocalSet::new()
        .run_until(windows_workspaces_and_idle())
        .await;
}

async fn windows_workspaces_and_idle() {
    let _selection = SESSION_SELECTION.lock().await;
    let session = Session::require();
    let display = session.display_socket();
    // an earlier test's copy outlives it in the `wl-copy` that serves it; cleared before the service
    // starts, which would otherwise keep serving it
    let clear = display.clone();
    spawn_blocking(move || wl_clipboard(&clear, "wl-copy", &["--clear"], Some(b"")))
        .await
        .unwrap();

    let mut running = Running::start(display).await;

    // nothing is wanted yet: the compositor's registry says what is supported, and nothing is bound
    until(&mut running.states.toplevels, |state| {
        state.supported.is_some()
    })
    .await;
    until(&mut running.states.workspaces, |state| {
        state.supported.is_some()
    })
    .await;
    until(&mut running.states.idle, |state| state.supported.is_some()).await;
    assert!(
        running.states.toplevels.get().supported == Some(true)
            && running.states.workspaces.get().supported == Some(true)
            && running.states.idle.get().supported == Some(true)
            && running.states.toplevels.get().toplevels.is_empty()
            && running.states.workspaces.get().workspaces.is_empty()
    );

    running.commands.send(Command::WantToplevels(true));
    running.commands.send(Command::WantWorkspaces(true));
    running
        .commands
        .send(Command::WantIdle(vec![Duration::from_secs(1)]));
    running.commands.send(Command::WantOutputs(true));
    running.commands.send(Command::WantClipboard(true));
    running.commands.send(Command::WantClipboardHistory(true));
    check_windows(&mut running, &session).await;
    check_outputs(&mut running, &session).await;
    check_clipboard(&mut running).await;
    check_capture(&mut running, &session).await;
    check_workspaces(&mut running, &session).await;
    check_idle(&mut running, &session).await;

    // nothing wanted any more: the lists empty and the connection closes
    running.commands.send(Command::WantToplevels(false));
    running.commands.send(Command::WantWorkspaces(false));
    running.commands.send(Command::WantIdle(Vec::new()));
    running.commands.send(Command::WantOutputs(false));
    running.commands.send(Command::WantClipboard(false));
    until(&mut running.states.clipboard, |state| {
        state.supported == Some(true) && state.selection.is_none() && state.history.is_empty()
    })
    .await;
    until(&mut running.states.outputs, |state| {
        state.supported == Some(true) && state.heads.is_empty()
    })
    .await;
    until(&mut running.states.toplevels, |state| {
        state.supported == Some(true) && state.toplevels.is_empty()
    })
    .await;
    until(&mut running.states.workspaces, |state| {
        state.supported == Some(true) && state.workspaces.is_empty()
    })
    .await;
    until(&mut running.states.idle, |state| {
        state.supported == Some(true) && state.timeouts.is_empty()
    })
    .await;

    check_outliving_demand(&mut running).await;

    running.started.shutdown().await;
}

/// Setting the selection needs no window to want the clipboard: the connection opens for the
/// command and the selection it sets is served after. Prints how long the first paste waited, with
/// the connection cold (nothing open) and warm (a selection of ours holds it).
#[tokio::test(flavor = "current_thread")]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn real_sway_a_copy_opens_the_clipboard_for_itself() {
    LocalSet::new()
        .run_until(a_copy_opens_the_clipboard())
        .await;
}

async fn a_copy_opens_the_clipboard() {
    use std::time::Instant;
    let _selection = SESSION_SELECTION.lock().await;

    let session = Session::require();
    let display = session.display_socket();
    let mut running = Running::start(display.clone()).await;
    let commands = &running.started.commands;

    // the time `wl-paste` takes against a selection that is there, to take off the rest
    copy_with(&display, b"baseline").await;
    let started = Instant::now();
    assert_eq!(paste_now(&display).await, b"baseline");
    let paste_cost = started.elapsed();

    let mut waited = Vec::new();
    for (round, text) in [
        "cold",
        "cold 2",
        "cold 3",
        "cold 4",
        "cold 5",
        "warm",
        "warm again",
    ]
    .into_iter()
    .enumerate()
    {
        if round < 5 {
            // another client's selection: ours is gone and the connection with it
            copy_with(&display, b"someone else's").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let started = Instant::now();
        commands.send(Command::SetClipboardText(Text(text.into())));
        let pasted = loop {
            let pasted = paste_now(&display).await;
            if pasted == text.as_bytes() {
                break started.elapsed();
            }
            assert!(started.elapsed() < PATIENCE, "never served `{text}`");
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        println!("{text}: pasted after {pasted:?} (a paste alone takes {paste_cost:?})");
        waited.push(pasted);
    }
    // the selection is served with nothing wanting anything, until another client copies
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(paste_now(&display).await, b"warm again");

    // a still copied with no wish for the clipboard: the picture is the selection afterwards
    commands.send(Command::WantOutputs(true));
    let outputs = until(&mut running.started.states.outputs, |state| {
        !state.heads.is_empty()
    })
    .await;
    commands.send(Command::WantOutputs(false));
    let (name, _, _) = first_output(&outputs);
    commands.send(Command::CaptureStill(output_target(&name)));
    until(&mut running.started.states.capture, |state| {
        state.status == StillStatus::Ready
    })
    .await;
    let started = Instant::now();
    commands.send(Command::CopyStill { region: None });
    assert_eq!(
        running.started.ended::<capture::Copy>("Capture").await,
        AttemptValue::DONE
    );
    println!("the still was copied after {:?}", started.elapsed());
    commands.send(Command::DiscardStill);
    until(&mut running.started.states.capture, |state| {
        state.still.is_none()
    })
    .await;
    let types = {
        let display = display.clone();
        spawn_blocking(move || wl_clipboard(&display, "wl-paste", &["--list-types"], None))
            .await
            .unwrap()
    };
    assert!(String::from_utf8_lossy(&types).contains("image/png"));
    copy_with(&display, b"over").await;
    assert_eq!(paste_now(&display).await, b"over");
    running.started.shutdown().await;
}

/// A copy that arrives while the compositor's socket isn't there yet isn't lost: the failed connect
/// restarts the service, which opens the connection for the copy once the socket exists.
#[tokio::test(flavor = "current_thread")]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn real_sway_a_copy_waits_for_a_compositor_that_is_not_up_yet() {
    LocalSet::new().run_until(a_copy_waits()).await;
}

async fn a_copy_waits() {
    let _selection = SESSION_SELECTION.lock().await;
    let session = Session::require();
    let display = session.display_socket();
    let directory = tempfile::tempdir().expect("a directory for the socket");
    let late = directory.path().join("wayland-late");
    let running = atria_test_support::Running::<Protocols>::start(ProtocolsConfig::new(
        late.clone(),
        InputMethodPolicy::Off,
    ));
    let commands = Commands::new(&running);

    commands.send(Command::SetClipboardText(Text("early".into())));
    // long enough for the first connect to fail
    tokio::time::sleep(Duration::from_millis(500)).await;
    std::os::unix::fs::symlink(&display, &late).expect("the socket appears");

    let started = std::time::Instant::now();
    while paste_now(&display).await != b"early" {
        assert!(started.elapsed() < PATIENCE, "the copy was lost");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    running.shutdown().await;
}

async fn copy_with(display: &Path, input: &'static [u8]) {
    let display = display.to_path_buf();
    spawn_blocking(move || {
        wl_clipboard(&display, "wl-copy", &["--type", "text/plain"], Some(input))
    })
    .await
    .unwrap();
}

async fn paste_now(display: &Path) -> Vec<u8> {
    let display = display.to_path_buf();
    spawn_blocking(move || {
        let output = Process::new("wl-paste")
            .args(["--no-newline"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("WAYLAND_DISPLAY", display)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .unwrap();
        output.stdout
    })
    .await
    .unwrap()
}
