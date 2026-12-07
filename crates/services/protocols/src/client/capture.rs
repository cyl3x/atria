//! Capturing: the objects bound while a preview is asked for or a still is wanted, and one capture
//! at a time through a shared-memory pool.
//!
//! One job runs at once, the stills (in the order asked) before the previews, so the pool holds one
//! frame and no more.
//! `ext-image-copy-capture-v1` is used where the compositor has it, `zwlr_screencopy_manager_v1`
//! for outputs where it hasn't; windows need the ext protocols. A job makes its session, waits for
//! the constraints, asks for one frame, and when it is ready reads it out of the pool on the
//! blocking pool, scaled and turned upright, so neither the services runtime nor the UI thread
//! touches a full frame. Sessions are made per frame: a persistent one would need its
//! buffer-constraint changes tracked.
//!
//! Pixels exist in memory only: a frame is kept until the next replaces it or nothing wants it,
//! and goes nowhere but the file or the clipboard an action names. Nothing here logs pixels.
//! Frames carry no cursor, every frame is a full copy, and only the formats of `PixelFormat` are
//! read: a dmabuf or wider format is ignored.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_core::Pixels;
use tokio::task::JoinSet;
use tracing::debug;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, Flags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::{Client, Demand};
use crate::command::{Command, Ended};
use crate::frames::{self, DEFAULT_PREVIEW, Layout, PixelFormat, Schedule};
use crate::outputs::transform_from_wire;
use crate::state::{CaptureFailureReason, CaptureState, CaptureTarget, Region, Shot, Transform};
use atria_core::actor::Failure;

/// How long a capture has before it is given up: the compositor never answering must not hold up
/// the ones behind it.
const JOB_PATIENCE: Duration = Duration::from_secs(5);

/// How long a still waits for its source to appear (an output whose name hasn't arrived, a window
/// whose list entry hasn't) before it fails.
const SOURCE_PATIENCE: Duration = Duration::from_secs(3);

/// The largest frame accepted from the compositor, in bytes: what it announces is untrusted, and
/// a pool this big is already 8K at 4 bytes a pixel.
const MAX_FRAME_BYTES: usize = 192 << 20;

/// What the blocking pool hands back. No `Debug`: it carries pixels.
pub(crate) enum Finished {
    Frame {
        job: u64,
        outcome: Result<Rendered, &'static str>,
    },
    Saved {
        request: u64,
        outcome: Result<PathBuf, String>,
    },
    Encoded {
        request: u64,
        outcome: Result<Arc<[u8]>, &'static str>,
    },
}

/// A frame as the blocking pool made it.
pub(crate) struct Rendered {
    pixels: Pixels,
    source: (u32, u32),
}

/// Why a job is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Preview,
    Still,
}

/// The request a still's capture answers: its number and the name of the still.
#[derive(Debug, Clone)]
struct Named {
    request: u64,
    name: String,
}

/// The capture in flight, with every object it made.
struct Job {
    id: u64,
    purpose: Purpose,
    /// What the capture is for, when it is a still's.
    still: Option<Named>,
    target: CaptureTarget,
    deadline: Instant,
    session: Option<ExtImageCopyCaptureSessionV1>,
    size: Option<(u32, u32)>,
    formats: Vec<Format>,
    frame: Option<Frame>,
    buffer: Option<WlBuffer>,
    layout: Option<Layout>,
    transform: Transform,
}

enum Frame {
    Ext(ExtImageCopyCaptureFrameV1),
    Wlr(ZwlrScreencopyFrameV1),
}

impl Job {
    /// Lets go of every object. A frame the compositor is still writing is let go too: the
    /// pool outlives the job, and a late write lands in memory nobody reads.
    fn destroy(&mut self) {
        match self.frame.take() {
            Some(Frame::Ext(frame)) => frame.destroy(),
            Some(Frame::Wlr(frame)) => frame.destroy(),
            None => {}
        }
        if let Some(session) = self.session.take() {
            session.destroy();
        }
        if let Some(buffer) = self.buffer.take() {
            buffer.destroy();
        }
    }
}

/// A still asked for that waits for the job before it, or for its source to be known.
struct Queued {
    still: Named,
    target: CaptureTarget,
    until: Instant,
}

/// The shared memory the compositor writes frames into: one file, grown as needed.
pub(super) struct Pool {
    pub(super) file: Arc<File>,
    pub(super) wl: WlShmPool,
    capacity: usize,
}

impl Pool {
    /// A pool of `bytes`.
    pub(super) fn new(
        shm: &WlShm,
        qh: &QueueHandle<Client>,
        bytes: usize,
    ) -> Result<Self, &'static str> {
        let size = i32::try_from(bytes).map_err(|_cause| "the frame is too large")?;
        let fd = rustix::fs::memfd_create("atria-capture", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(|_cause| "no memory for the frame")?;
        let file = File::from(fd);
        file.set_len(bytes as u64)
            .map_err(|_cause| "no memory for the frame")?;
        let wl = shm.create_pool(file.as_fd(), size, qh, ());
        Ok(Self {
            file: Arc::new(file),
            wl,
            capacity: bytes,
        })
    }

    /// Makes room for `bytes`.
    pub(super) fn grow(&mut self, bytes: usize) -> Result<(), &'static str> {
        if self.capacity >= bytes {
            return Ok(());
        }
        let size = i32::try_from(bytes).map_err(|_cause| "the frame is too large")?;
        self.file
            .set_len(bytes as u64)
            .map_err(|_cause| "no memory for the frame")?;
        self.wl.resize(size);
        self.capacity = bytes;
        Ok(())
    }
}

/// A still, as held until another of its name replaces it or nothing wants it.
struct Kept {
    name: String,
    pixels: Pixels,
}

#[derive(Default)]
pub(super) struct LiveCapture {
    copy: Option<ExtImageCopyCaptureManagerV1>,
    output_source: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    pub(super) screencopy: Option<ZwlrScreencopyManagerV1>,
    pub(super) shm: Option<WlShm>,
    pool: Option<Pool>,
    /// The most a preview job needed of the pool: a bigger pool (a still's) is let go after.
    preview_bytes: usize,
    /// The targets previews are taken of, once they exist.
    explicit: Vec<CaptureTarget>,
    /// The wanted targets that exist and can be captured, in order: each has a row in the state.
    present: Vec<CaptureTarget>,
    schedule: Schedule,
    size: (u32, u32),
    queue: Vec<Queued>,
    job: Option<Job>,
    next_job: u64,
    previews: Vec<Shot>,
    stills: Vec<Kept>,
    /// The file the latest save wrote.
    saved: Option<PathBuf>,
    work: JoinSet<()>,
}

/// A row for each target in `present`, in that order: its held frame, or a waiting row.
fn rows(present: &[CaptureTarget], held: &[Shot]) -> Vec<Shot> {
    present
        .iter()
        .map(|target| {
            held.iter()
                .find(|frame| frame.target == *target)
                .cloned()
                .unwrap_or_else(|| Shot::waiting(target.clone()))
        })
        .collect()
}

impl LiveCapture {
    /// Runs `task` on the blocking pool and sends what it returns to `finished`.
    fn spawn_work(
        &mut self,
        finished: tokio::sync::mpsc::UnboundedSender<Finished>,
        task: impl FnOnce() -> Finished + Send + 'static,
    ) {
        // a finished task keeps its slot until joined
        while self.work.try_join_next().is_some() {}
        let job = atria_core::spawn_blocking(task);
        self.work.spawn(async move {
            // the receiver is gone when the service is stopping: nobody to tell
            if let Ok(done) = job.await {
                let _gone = finished.send(done);
            }
        });
    }

    fn ext(&self) -> bool {
        self.copy.is_some() && self.shm.is_some()
    }

    fn toplevels_supported(&self) -> bool {
        self.ext() && self.toplevel_source.is_some()
    }

    fn supported(&self) -> bool {
        self.ext() || (self.screencopy.is_some() && self.shm.is_some())
    }

    fn job_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.job.as_mut().filter(|job| job.id == id)
    }

    /// When capturing next has something to do: a preview falls due, or the capture running or
    /// waiting for its source gives up.
    pub(super) fn deadline(&self) -> Option<Instant> {
        let job = self.job.as_ref().map(|job| job.deadline);
        let (queued, previews) = match self.job {
            None => (
                self.queue.iter().map(|queued| queued.until).min(),
                self.schedule.deadline(),
            ),
            Some(_) => (None, None),
        };
        [job, queued, previews].into_iter().flatten().min()
    }

    /// Whether the compositor is asked for a newer still of `name`: what is held then is the
    /// older one, which a save or a copy doesn't take.
    fn capturing(&self, name: &str) -> bool {
        self.queue.iter().any(|queued| queued.still.name == name)
            || self
                .job
                .as_ref()
                .and_then(|job| job.still.as_ref())
                .is_some_and(|still| still.name == name)
    }

    /// The names of every still held or on its way.
    fn names(&self) -> Vec<String> {
        let running = self.job.as_ref().and_then(|job| job.still.as_ref());
        let mut names: Vec<String> = self
            .stills
            .iter()
            .map(|kept| kept.name.clone())
            .chain(self.queue.iter().map(|queued| queued.still.name.clone()))
            .chain(running.map(|still| still.name.clone()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

impl Client {
    /// Brings capturing in line with `demand`: binds what is needed while something is wanted,
    /// takes up the new still requests and drops the stills nothing wants, and lets everything
    /// go when nothing is.
    pub(super) fn watch_capture(&mut self, demand: &mut Demand) {
        if !demand.wants_capture() {
            self.stop_capture();
            return;
        }
        if self.capture.is_none() {
            self.start_capture();
        }
        let Some(live) = &mut self.capture else {
            return;
        };
        live.size = demand.preview_size.unwrap_or(DEFAULT_PREVIEW);
        live.schedule.set_interval(demand.preview_interval);
        live.explicit.clone_from(&demand.previews);
        live.schedule.set_live(&demand.live_previews);
        self.follow_sample(demand.sample);
        let Some(live) = &mut self.capture else {
            return;
        };
        for name in live.names() {
            if !demand.stills.contains(&name) {
                self.drop_still(&name);
            }
        }
        let taken = demand.captures_taken;
        for request in demand
            .captures
            .iter()
            .filter(|request| request.number > taken)
        {
            demand.captures_taken = demand.captures_taken.max(request.number);
            self.request_still(request.number, &request.name, request.target.clone());
        }
        self.pump_capture();
        self.refresh_capture();
    }

    /// Whether `target` has a row: it is there, and this compositor can capture it.
    fn capturable(&self, live: &LiveCapture, target: &CaptureTarget) -> bool {
        if !live.supported() {
            return false;
        }
        match target {
            CaptureTarget::Output(name) => self
                .outputs
                .values()
                .any(|output| output.name.as_deref() == Some(name.0.as_str())),
            CaptureTarget::Toplevel(window) => {
                live.toplevels_supported()
                    && self.toplevels.as_ref().is_some_and(|windows| {
                        windows
                            .book
                            .ext_key(window, windows.bound())
                            .is_some_and(|key| windows.list_handles.contains_key(&key))
                    })
            }
        }
    }

    /// Brings the targets in line with what is named and with the outputs and windows there are.
    /// Whether the rows of the state changed.
    fn sync_targets(&mut self) -> bool {
        let Some(live) = &self.capture else {
            return false;
        };
        let targets = live.explicit.clone();
        let mut unique: Vec<CaptureTarget> = Vec::with_capacity(targets.len());
        for target in targets {
            if !unique.contains(&target) {
                unique.push(target);
            }
        }
        let present: Vec<CaptureTarget> = unique
            .iter()
            .filter(|target| self.capturable(live, target))
            .cloned()
            .collect();
        let Some(live) = &mut self.capture else {
            return false;
        };
        if live.present == present {
            return false;
        }
        live.present = present;
        live.schedule.set_targets(&live.present);
        live.previews
            .retain(|preview| live.present.contains(&preview.target));
        true
    }

    fn start_capture(&mut self) {
        let copy = self.globals.bind(&self.qh, 1..=1, ()).ok();
        let output_source = self.globals.bind(&self.qh, 1..=1, ()).ok();
        let toplevel_source = self.globals.bind(&self.qh, 1..=1, ()).ok();
        let screencopy = self.globals.bind(&self.qh, 3..=3, ()).ok();
        let shm = self.globals.bind(&self.qh, 1..=1, ()).ok();
        debug!(
            copy = copy.is_some(),
            screencopy = screencopy.is_some(),
            toplevels = toplevel_source.is_some(),
            "capturing"
        );
        self.capture = Some(LiveCapture {
            copy,
            output_source,
            toplevel_source,
            screencopy,
            shm,
            size: DEFAULT_PREVIEW,
            ..LiveCapture::default()
        });
    }

    pub(super) fn stop_capture(&mut self) {
        self.cancel_sample();
        // the captures that never land end failed, not busy for ever
        for name in self
            .capture
            .as_ref()
            .map(LiveCapture::names)
            .unwrap_or_default()
        {
            self.drop_still(&name);
        }
        let Some(mut live) = self.capture.take() else {
            return;
        };
        if let Some(job) = &mut live.job {
            job.destroy();
        }
        if let Some(pool) = live.pool.take() {
            pool.wl.destroy();
        }
        if let Some(copy) = live.copy.take() {
            copy.destroy();
        }
        if let Some(manager) = live.output_source.take() {
            manager.destroy();
        }
        if let Some(manager) = live.toplevel_source.take() {
            manager.destroy();
        }
        if let Some(manager) = live.screencopy.take() {
            manager.destroy();
        }
        self.updates.capture = Some(CaptureState::default());
    }

    pub(super) fn refresh_capture(&mut self) {
        let Some(live) = &self.capture else {
            return;
        };
        let previews = rows(&live.present, &live.previews);
        self.updates.capture = Some(CaptureState {
            supported: Some(live.supported()),
            toplevels_supported: live.toplevels_supported(),
            previews,
            stills: live
                .stills
                .iter()
                .map(|kept| (kept.name.clone(), kept.pixels.clone()))
                .collect(),
            sample: self.sampling.shown(),
            saved: live.saved.clone(),
        });
    }

    /// Queues the capture of `target` as the still of `name`, in place of the one `name` has
    /// queued.
    fn request_still(&mut self, request: u64, name: &str, target: CaptureTarget) {
        let Some(live) = &mut self.capture else {
            return;
        };
        let replaced: Vec<u64> = live
            .queue
            .iter()
            .filter(|queued| queued.still.name == name)
            .map(|queued| queued.still.request)
            .collect();
        live.queue.retain(|queued| queued.still.name != name);
        live.queue.push(Queued {
            still: Named {
                request,
                name: name.to_owned(),
            },
            target,
            until: Instant::now() + SOURCE_PATIENCE,
        });
        for request in replaced {
            self.end_capture(
                request,
                Failure::new(
                    CaptureFailureReason::Failed,
                    "a newer capture of the name took its place",
                ),
            );
        }
    }

    fn end_capture(&mut self, request: u64, failure: Failure<CaptureFailureReason>) {
        self.ended.push(Ended::Capture {
            request,
            outcome: Err(failure),
        });
    }

    /// The still `name` and everything about it goes: nothing shows it any more. A capture of
    /// it that was under way ends failed.
    fn drop_still(&mut self, name: &str) {
        let Some(live) = &mut self.capture else {
            return;
        };
        live.stills.retain(|kept| kept.name != name);
        let mut dropped: Vec<u64> = live
            .queue
            .iter()
            .filter(|queued| queued.still.name == name)
            .map(|queued| queued.still.request)
            .collect();
        live.queue.retain(|queued| queued.still.name != name);
        let running = live
            .job
            .as_ref()
            .and_then(|job| job.still.as_ref())
            .filter(|still| still.name == name)
            .map(|still| still.request);
        dropped.extend(running);
        if running.is_some() {
            self.end_job();
        }
        for request in dropped {
            self.end_capture(
                request,
                Failure::new(
                    CaptureFailureReason::Failed,
                    "the still was dropped before it came",
                ),
            );
        }
        self.release_pool_if_idle();
    }

    /// Starts the next capture if none runs: a queued still first, then the preview that is due.
    pub(super) fn pump_capture(&mut self) {
        if self.sync_targets() {
            self.refresh_capture();
        }
        self.pump_sample();
        let now = Instant::now();
        let Some(live) = &mut self.capture else {
            return;
        };
        if live.job.is_some() {
            return;
        }
        let waiting = std::mem::take(&mut live.queue);
        let mut kept = Vec::new();
        let mut started = false;
        for queued in waiting {
            if started {
                kept.push(queued);
                continue;
            }
            let named = Some(queued.still.clone());
            match self.begin(Purpose::Still, &queued.target, named) {
                Begin::Started => started = true,
                Begin::Unresolved if now < queued.until => kept.push(queued),
                Begin::Unresolved => self.fail_still(
                    queued.still.request,
                    CaptureFailureReason::NotFound,
                    "no such output or window",
                ),
                Begin::Unsupported(reason) => self.fail_still(
                    queued.still.request,
                    CaptureFailureReason::NotSupported,
                    reason,
                ),
            }
        }
        if let Some(live) = &mut self.capture {
            live.queue = kept;
        }
        if started {
            return;
        }
        while let Some(live) = &mut self.capture
            && live.job.is_none()
            && let Some(target) = live.schedule.next(now)
        {
            // A target that can't start keeps its row and last frame; it is tried again next round
            if !matches!(self.begin(Purpose::Preview, &target, None), Begin::Started)
                && let Some(live) = &mut self.capture
            {
                live.schedule.failed(&target);
            }
        }
    }

    fn fail_still(&mut self, request: u64, reason: CaptureFailureReason, detail: &str) {
        self.end_capture(request, Failure::new(reason, detail));
        self.refresh_capture();
    }

    /// Makes the source, and the session or the frame, for `target`.
    fn begin(&mut self, purpose: Purpose, target: &CaptureTarget, still: Option<Named>) -> Begin {
        let Some(live) = &self.capture else {
            return Begin::Unsupported("capture is not wanted");
        };
        if !live.supported() {
            return Begin::Unsupported("the compositor can't capture");
        }
        let id = live.next_job;
        let mut job = Job {
            id,
            purpose,
            still,
            target: target.clone(),
            deadline: Instant::now() + JOB_PATIENCE,
            session: None,
            size: None,
            formats: Vec::new(),
            frame: None,
            buffer: None,
            layout: None,
            transform: Transform::Normal,
        };
        let started = match target {
            CaptureTarget::Output(name) => {
                let Some(output) = self
                    .outputs
                    .values()
                    .find(|output| output.name.as_deref() == Some(name.0.as_str()))
                    .map(|output| output.proxy.clone())
                else {
                    return Begin::Unresolved;
                };
                self.begin_output(&mut job, &output)
            }
            CaptureTarget::Toplevel(window) => {
                let handle = self.toplevels.as_ref().and_then(|live| {
                    live.book
                        .ext_key(window, live.bound())
                        .and_then(|key| live.list_handles.get(&key))
                        .cloned()
                });
                let Some(handle) = handle else {
                    return if live.toplevel_source.is_some() {
                        Begin::Unresolved
                    } else {
                        Begin::Unsupported("windows can't be captured here")
                    };
                };
                self.begin_toplevel(&mut job, &handle)
            }
        };
        match started {
            Ok(()) => {
                debug!(id, ?purpose, "capture started");
                if let Some(live) = &mut self.capture {
                    live.next_job += 1;
                    live.job = Some(job);
                }
                Begin::Started
            }
            Err(reason) => {
                job.destroy();
                Begin::Unsupported(reason)
            }
        }
    }

    fn begin_output(&self, job: &mut Job, output: &WlOutput) -> Result<(), &'static str> {
        let Some(live) = &self.capture else {
            return Err("capture is not wanted");
        };
        if let (true, Some(copy), Some(manager)) = (live.ext(), &live.copy, &live.output_source) {
            let source = manager.create_source(output, &self.qh, ());
            job.session = Some(copy.create_session(&source, Options::empty(), &self.qh, job.id));
            source.destroy();
            return Ok(());
        }
        let manager = live
            .screencopy
            .as_ref()
            .ok_or("outputs can't be captured")?;
        job.frame = Some(Frame::Wlr(
            manager.capture_output(0, output, &self.qh, job.id),
        ));
        Ok(())
    }

    fn begin_toplevel(
        &self,
        job: &mut Job,
        handle: &ExtForeignToplevelHandleV1,
    ) -> Result<(), &'static str> {
        let live = self.capture.as_ref().ok_or("capture is not wanted")?;
        let (Some(copy), Some(manager)) = (&live.copy, &live.toplevel_source) else {
            return Err("windows can't be captured here");
        };
        let source = manager.create_source(handle, &self.qh, ());
        job.session = Some(copy.create_session(&source, Options::empty(), &self.qh, job.id));
        source.destroy();
        Ok(())
    }

    /// Ends the job in flight with whatever it holds.
    fn end_job(&mut self) {
        if let Some(live) = &mut self.capture
            && let Some(mut job) = live.job.take()
        {
            job.destroy();
        }
        self.release_pool_if_idle();
    }

    /// The pool goes when it is bigger than the previews need, or nothing previews.
    fn release_pool_if_idle(&mut self) {
        let Some(live) = &mut self.capture else {
            return;
        };
        if live.job.is_some() {
            return;
        }
        let wasteful = live
            .pool
            .as_ref()
            .is_some_and(|pool| live.present.is_empty() || pool.capacity > live.preview_bytes);
        if wasteful && let Some(pool) = live.pool.take() {
            pool.wl.destroy();
        }
    }

    /// The job failed: a preview keeps its row and last frame and is retried at its next turn, a
    /// still says why.
    fn fail_job(&mut self, id: u64, reason: CaptureFailureReason, detail: &str) {
        let Some(live) = &mut self.capture else {
            return;
        };
        let Some(job) = live.job_mut(id) else {
            return;
        };
        let (purpose, target, still) = (job.purpose, job.target.clone(), job.still.clone());
        debug!(id, detail, "capture failed");
        self.end_job();
        if purpose == Purpose::Preview
            && let Some(live) = &mut self.capture
        {
            live.schedule.failed(&target);
        }
        if let Some(still) = still {
            self.fail_still(still.request, reason, detail);
        }
        self.pump_capture();
    }

    /// Makes room in the pool for `bytes` and a buffer on it.
    fn buffer_for(&mut self, layout: Layout) -> Result<WlBuffer, &'static str> {
        let bytes = layout
            .stride
            .checked_mul(to_usize(layout.height))
            .filter(|bytes| *bytes <= MAX_FRAME_BYTES)
            .ok_or("the frame is too large")?;
        let live = self.capture.as_mut().ok_or("capture is not wanted")?;
        if let Some(pool) = &mut live.pool {
            pool.grow(bytes)?;
        } else {
            let shm = live
                .shm
                .as_ref()
                .ok_or("the compositor has no shared memory")?;
            live.pool = Some(Pool::new(shm, &self.qh, bytes)?);
        }
        if live
            .job
            .as_ref()
            .is_some_and(|job| job.purpose == Purpose::Preview)
        {
            live.preview_bytes = live.preview_bytes.max(bytes);
        }
        let pool = live.pool.as_ref().ok_or("no memory for the frame")?;
        let to_i32 = |value: u32| i32::try_from(value).map_err(|_cause| "the frame is too large");
        Ok(pool.wl.create_buffer(
            0,
            to_i32(layout.width)?,
            to_i32(layout.height)?,
            i32::try_from(layout.stride).map_err(|_cause| "the frame is too large")?,
            layout.format.wire(),
            &self.qh,
            (),
        ))
    }

    /// The session has sent all its constraints: ask for the frame.
    fn session_done(&mut self, id: u64) {
        let Some(live) = &mut self.capture else {
            return;
        };
        let Some(job) = live.job_mut(id) else {
            return;
        };
        if job.frame.is_some() {
            return;
        }
        let (Some((width, height)), Some(format)) = (job.size, PixelFormat::choose(&job.formats))
        else {
            self.fail_job(
                id,
                CaptureFailureReason::NotSupported,
                "the compositor offers no format that can be read",
            );
            return;
        };
        let layout = Layout {
            width,
            height,
            stride: to_usize(width) * 4,
            format,
        };
        let buffer = match self.buffer_for(layout) {
            Ok(buffer) => buffer,
            Err(reason) => {
                self.fail_job(id, CaptureFailureReason::NotSupported, reason);
                return;
            }
        };
        let Some(job) = self.capture.as_mut().and_then(|live| live.job_mut(id)) else {
            buffer.destroy();
            return;
        };
        let (Some(session), Ok(width), Ok(height)) =
            (&job.session, i32::try_from(width), i32::try_from(height))
        else {
            buffer.destroy();
            return;
        };
        let frame = session.create_frame(&self.qh, id);
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width, height);
        frame.capture();
        job.layout = Some(layout);
        job.buffer = Some(buffer);
        job.frame = Some(Frame::Ext(frame));
    }

    /// The compositor says the frame is in the pool: read it on the blocking pool.
    fn frame_ready(&mut self, id: u64) {
        let Some(live) = &mut self.capture else {
            return;
        };
        let (size, pool) = (
            live.size,
            live.pool.as_ref().map(|pool| Arc::clone(&pool.file)),
        );
        let Some(job) = live.job_mut(id) else {
            return;
        };
        let (Some(layout), Some(file)) = (job.layout, pool) else {
            self.fail_job(
                id,
                CaptureFailureReason::NotSupported,
                "the frame has no memory",
            );
            return;
        };
        let out_size = match job.purpose {
            Purpose::Preview => frames::fit(layout.width, layout.height, size),
            Purpose::Still => (layout.width, layout.height),
        };
        let transform = job.transform;
        let finished = self.finished_captures.clone();
        if let Some(live) = &mut self.capture {
            live.spawn_work(finished, move || Finished::Frame {
                job: id,
                outcome: render(&file, layout, out_size, transform),
            });
        }
    }

    /// Takes in what the blocking pool finished.
    pub(super) fn capture_finished(&mut self, finished: Finished) {
        match finished {
            Finished::Frame { job, outcome } => self.frame_rendered(job, outcome),
            Finished::Saved { request, outcome } => {
                let outcome = match outcome {
                    Ok(path) => {
                        // a newer save names the file
                        if request == self.save_serial
                            && let Some(live) = &mut self.capture
                        {
                            live.saved = Some(path);
                        }
                        Ok(())
                    }
                    Err(reason) => Err(Failure::new(CaptureFailureReason::Write, reason)),
                };
                self.ended.push(Ended::Save { request, outcome });
                self.refresh_capture();
            }
            Finished::Encoded { request, outcome } => {
                // a newer copy owns the clipboard: this one's picture isn't put there
                let outcome = if request == self.copy_serial {
                    match outcome {
                        Ok(png) => self.set_clipboard_bytes(png, &["image/png"]),
                        Err(reason) => Err(reason),
                    }
                    .map_err(|reason| Failure::new(CaptureFailureReason::Write, reason))
                } else {
                    Err(Failure::new(
                        CaptureFailureReason::Failed,
                        "a newer copy took its place",
                    ))
                };
                self.ended.push(Ended::Copy { request, outcome });
                self.refresh_capture();
            }
        }
    }

    fn frame_rendered(&mut self, id: u64, outcome: Result<Rendered, &'static str>) {
        let Some(live) = &mut self.capture else {
            return;
        };
        let Some(job) = live.job_mut(id) else {
            return;
        };
        let (purpose, target, still) = (job.purpose, job.target.clone(), job.still.clone());
        let rendered = match outcome {
            Ok(rendered) => rendered,
            Err(reason) => {
                self.fail_job(id, CaptureFailureReason::NotSupported, reason);
                return;
            }
        };
        self.end_job();
        let Some(live) = &mut self.capture else {
            return;
        };
        match purpose {
            Purpose::Preview => {
                let preview = Shot {
                    target: target.clone(),
                    pixels: Some(rendered.pixels),
                    source_width: rendered.source.0,
                    source_height: rendered.source.1,
                };
                match live.previews.iter_mut().find(|held| held.target == target) {
                    Some(held) => *held = preview,
                    None => live.previews.push(preview),
                }
            }
            Purpose::Still => {
                if let Some(Named { request, name }) = still {
                    let pixels = rendered.pixels;
                    match live.stills.iter_mut().find(|kept| kept.name == name) {
                        Some(kept) => kept.pixels = pixels,
                        None => live.stills.push(Kept { name, pixels }),
                    }
                    self.ended.push(Ended::Capture {
                        request,
                        outcome: Ok(()),
                    });
                }
            }
        }
        self.pump_capture();
        self.refresh_capture();
    }

    /// Gives up on a capture the compositor hasn't answered, and on a still whose source never
    /// appeared; then goes on to the next.
    pub(super) fn expire_capture(&mut self, now: Instant) {
        let Some(live) = &self.capture else {
            return;
        };
        if let Some(job) = live.job.as_ref().filter(|job| job.deadline <= now) {
            let id = job.id;
            self.fail_job(
                id,
                CaptureFailureReason::TimedOut,
                "the compositor didn't answer",
            );
        }
        self.pump_capture();
    }

    pub(super) fn capture_command(&mut self, command: &Command) {
        match command {
            Command::SaveStill {
                request,
                name,
                path,
                region,
            } => self.save_still(*request, name, path.clone(), *region),
            Command::CopyStill {
                request,
                name,
                region,
            } => self.copy_still(*request, name, *region),
            Command::DiscardStill(name) => {
                self.drop_still(name);
                self.pump_capture();
            }
            _ => return,
        }
        self.refresh_capture();
    }

    /// The still `name` to work with, or `None` while there is none or a newer one is on its way.
    fn held_still(&self, name: &str) -> Option<Pixels> {
        let live = self.capture.as_ref()?;
        if live.capturing(name) {
            return None;
        }
        live.stills
            .iter()
            .find(|kept| kept.name == name)
            .map(|kept| kept.pixels.clone())
    }

    fn no_still() -> Failure<CaptureFailureReason> {
        Failure::new(CaptureFailureReason::NotReady, "there is no still")
    }

    fn save_still(&mut self, request: u64, name: &str, path: PathBuf, region: Option<Region>) {
        let Some(pixels) = self.held_still(name) else {
            self.ended.push(Ended::Save {
                request,
                outcome: Err(Self::no_still()),
            });
            return;
        };
        let finished = self.finished_captures.clone();
        self.save_serial = request;
        let Some(live) = &mut self.capture else {
            return;
        };
        live.spawn_work(finished, move || Finished::Saved {
            request,
            outcome: write_file(&path, &pixels, region).map(|()| path),
        });
    }

    fn copy_still(&mut self, request: u64, name: &str, region: Option<Region>) {
        let Some(pixels) = self.held_still(name) else {
            self.ended.push(Ended::Copy {
                request,
                outcome: Err(Self::no_still()),
            });
            return;
        };
        // not in the capture's own set: the copy lands even when the still is discarded, or
        // nothing wants a capture any more, before the picture is encoded
        self.copy_serial = request;
        let finished = self.finished_captures.clone();
        while self.copies.try_join_next().is_some() {}
        let job = atria_core::spawn_blocking(move || Finished::Encoded {
            request,
            outcome: encode(&pixels, region),
        });
        self.copies.spawn(async move {
            if let Ok(done) = job.await {
                let _gone = finished.send(done);
            }
        });
    }
}

enum Begin {
    Started,
    /// The target isn't known yet, or any more.
    Unresolved,
    Unsupported(&'static str),
}

fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// The frame in `file` scaled to `size` and turned upright.
fn render(
    file: &File,
    layout: Layout,
    size: (u32, u32),
    transform: Transform,
) -> Result<Rendered, &'static str> {
    let (rgba, width, height) = frames::render(layout, size, |offset, buffer| {
        file.read_exact_at(buffer, offset)
    })
    .map_err(|_cause| "the frame could not be read")?;
    let (rgba, width, height) = frames::upright(rgba, width, height, transform);
    let source = if transform.swaps_axes() {
        (layout.height, layout.width)
    } else {
        (layout.width, layout.height)
    };
    Ok(Rendered {
        pixels: Pixels::new(width, height, &rgba).ok_or("the frame has the wrong size")?,
        source,
    })
}

/// The region of `pixels` (all of it without one) as a PNG in `path`, readable by its owner only.
///
/// The PNG is written to a new file beside `path` (created exclusively, so nothing planted at its
/// name is followed) and renamed over it: a file at `path` is replaced and a symlink there is
/// replaced, not followed, and in a sticky directory such as `/tmp` another user's file can't be.
/// A file that failed to write is removed. Missing directories on the way are created.
fn write_file(
    path: &std::path::Path,
    pixels: &Pixels,
    region: Option<Region>,
) -> Result<(), String> {
    let region = region_of(pixels, region).map_err(str::to_owned)?;
    let failed = |error: std::io::Error| format!("{}: {}", path.display(), error.kind());
    let directory = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(directory).map_err(failed)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".atria-screenshot-")
        .tempfile_in(directory)
        .map_err(failed)?;
    let mut writer = BufWriter::new(temporary.as_file_mut());
    frames::write_png(&mut writer, pixels.rgba(), pixels.width(), region).map_err(failed)?;
    writer.flush().map_err(failed)?;
    drop(writer);
    temporary
        .persist(path)
        .map_err(|error| failed(error.error))?;
    Ok(())
}

fn encode(pixels: &Pixels, region: Option<Region>) -> Result<Arc<[u8]>, &'static str> {
    let region = region_of(pixels, region)?;
    let mut png = Vec::new();
    frames::write_png(&mut png, pixels.rgba(), pixels.width(), region)
        .map_err(|_cause| "the image could not be encoded")?;
    Ok(png.into())
}

fn region_of(pixels: &Pixels, region: Option<Region>) -> Result<Region, &'static str> {
    let whole = Region {
        x: 0,
        y: 0,
        width: pixels.width(),
        height: pixels.height(),
    };
    frames::clamp(region.unwrap_or(whole), pixels.width(), pixels.height())
        .ok_or("the region is empty")
}

wayland_client::delegate_noop!(Client: ignore ExtImageCopyCaptureManagerV1);
wayland_client::delegate_noop!(Client: ignore ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(Client: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(Client: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(Client: ignore ZwlrScreencopyManagerV1);
wayland_client::delegate_noop!(Client: ignore WlShm);
wayland_client::delegate_noop!(Client: ignore WlShmPool);
wayland_client::delegate_noop!(Client: ignore WlBuffer);

impl Dispatch<ExtImageCopyCaptureSessionV1, u64> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.capture.count();
        let Some(job) = state.capture.as_mut().and_then(|live| live.job_mut(*id)) else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                job.size = Some((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                if let Ok(format) = format.into_result() {
                    job.formats.push(format);
                }
            }
            ext_image_copy_capture_session_v1::Event::Done => state.session_done(*id),
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.fail_job(*id, CaptureFailureReason::NotFound, "the source is gone");
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u64> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.capture.count();
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                if let Some(job) = state.capture.as_mut().and_then(|live| live.job_mut(*id)) {
                    job.transform = transform_from_wire(u32::from(transform));
                }
            }
            ext_image_copy_capture_frame_v1::Event::Ready => state.frame_ready(*id),
            ext_image_copy_capture_frame_v1::Event::Failed { .. } => {
                state.fail_job(
                    *id,
                    CaptureFailureReason::Compositor,
                    "the compositor could not capture it",
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, u64> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.capture.count();
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let readable = format.into_result().ok().and_then(PixelFormat::from_wire);
                if let (Some(job), Some(format)) = (
                    state.capture.as_mut().and_then(|live| live.job_mut(*id)),
                    readable,
                ) && job.layout.is_none()
                {
                    job.layout = Some(Layout {
                        width,
                        height,
                        stride: to_usize(stride),
                        format,
                    });
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => state.screencopy_copy(*id),
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                let inverted = flags
                    .into_result()
                    .is_ok_and(|flags| flags.contains(Flags::YInvert));
                if let Some(job) = state.capture.as_mut().and_then(|live| live.job_mut(*id)) {
                    job.transform = if inverted {
                        Transform::Flipped180
                    } else {
                        Transform::Normal
                    };
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.frame_ready(*id),
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.fail_job(
                    *id,
                    CaptureFailureReason::Compositor,
                    "the compositor could not capture it",
                );
            }
            _ => {}
        }
    }
}

impl Client {
    /// The screencopy frame has told its buffer types: make the buffer and copy into it.
    fn screencopy_copy(&mut self, id: u64) {
        let Some(layout) = self
            .capture
            .as_mut()
            .and_then(|live| live.job_mut(id))
            .and_then(|job| job.layout)
        else {
            self.fail_job(
                id,
                CaptureFailureReason::NotSupported,
                "the compositor offers no format that can be read",
            );
            return;
        };
        let buffer = match self.buffer_for(layout) {
            Ok(buffer) => buffer,
            Err(reason) => {
                self.fail_job(id, CaptureFailureReason::NotSupported, reason);
                return;
            }
        };
        match self.capture.as_mut().and_then(|live| live.job_mut(id)) {
            Some(Job {
                frame: Some(Frame::Wlr(frame)),
                buffer: slot,
                ..
            }) => {
                frame.copy(&buffer);
                *slot = Some(buffer);
            }
            _ => buffer.destroy(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::OutputId;
    use crate::client::CaptureRequest;
    use crate::testing::EmptyCompositor;
    use std::path::PathBuf;

    use super::*;
    use crate::client::Wayland;

    /// The fallback for compositors without ext-image-copy-capture-v1, which sway has, so the
    /// test takes the ext manager away before the first capture. Run inside a headless session:
    /// `headless -n NAME run cargo test -p atria-protocols --lib -- --ignored screencopy`.
    /// The output is idle: wlroots' screencopy-v1 asks for a frame itself (`needs_frame`), so
    /// sway commits and answers without any damage.
    #[tokio::test]
    #[ignore = "manual: needs a headless session, see the doc comment"]
    async fn screencopy_captures_an_output_where_ext_is_missing() {
        let session = PathBuf::from(
            std::env::var_os("ATRIA_TEST_HEADLESS").expect("not inside a headless session"),
        );
        let record = std::fs::read_to_string(session.join("env")).expect("the session's env file");
        let display = record
            .lines()
            .find_map(|line| line.strip_prefix("WAYLAND_DISPLAY="))
            .expect("WAYLAND_DISPLAY in the session's env file");
        let mut wayland = Wayland::connect(&session.join("runtime").join(display))
            .await
            .expect("a connection");
        let mut demand = Demand {
            stills: vec!["a".into()],
            captures: vec![CaptureRequest {
                number: 1,
                name: "a".into(),
                target: CaptureTarget::Output(OutputId("HEADLESS-1".into())),
            }],
            ..Demand::default()
        };
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.copy = None;
        assert!(
            live.screencopy.is_some(),
            "the compositor has no screencopy"
        );

        let ready = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                // a dispatch starts the capture, whose request waits in the buffer until a flush
                wayland.dispatch().unwrap();
                wayland.flush().unwrap();
                let state = wayland.take_updates().capture;
                let capture = wayland
                    .take_ended()
                    .into_iter()
                    .find_map(|ended| match ended {
                        Ended::Capture { outcome, .. } => Some(outcome),
                        _ => None,
                    });
                if let (Some(state), Some(outcome)) = (state, capture) {
                    return (state, outcome);
                }
                let deadline = wayland.deadline();
                tokio::select! {
                    () = async {
                        match deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                            None => std::future::pending().await,
                        }
                    } => wayland.expire(),
                    waited = wayland.wait() => waited.unwrap(),
                }
            }
        })
        .await;
        let (ready, outcome) = ready.expect("the capture never ended");
        assert!(outcome.is_ok(), "{outcome:?}");
        let (_, still) = ready.stills.into_iter().next().expect("a still");
        assert!(still.width() >= 640 && still.height() >= 480);
    }

    #[tokio::test]
    async fn a_still_request_is_taken_up_once_however_often_the_connection_is_made() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            captures: vec![CaptureRequest {
                number: 1,
                name: "a".into(),
                target: CaptureTarget::Output(OutputId("OUT".into())),
            }],
            ..Demand::default()
        };

        let mut first = Wayland::connect(&compositor.socket).await.unwrap();
        first.apply(&mut demand);
        assert!(
            took_up(&mut first),
            "the first connection takes the request up"
        );
        drop(first);

        let mut second = Wayland::connect(&compositor.socket).await.unwrap();
        second.apply(&mut demand);
        assert!(
            !took_up(&mut second),
            "a still held across a reconnect is not captured again"
        );

        demand.captures[0].number += 1;
        second.apply(&mut demand);
        assert!(took_up(&mut second), "a new request is taken up");
    }

    /// Whether a request for the still was taken up since the last call: a compositor that can't
    /// capture ends it at once.
    fn took_up(wayland: &mut Wayland) -> bool {
        wayland
            .take_ended()
            .iter()
            .any(|ended| matches!(ended, Ended::Capture { .. }))
    }

    /// Whether a still is asked of the compositor and hasn't come.
    fn capturing(wayland: &Wayland) -> bool {
        wayland
            .client
            .capture
            .as_ref()
            .is_some_and(|live| live.capturing("a"))
    }

    #[tokio::test]
    async fn a_capture_fails_for_a_compositor_that_cant_capture_and_a_save_before_it_for_want_of_a_still()
     {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            captures: vec![CaptureRequest {
                number: 1,
                name: "a".into(),
                target: CaptureTarget::Output(OutputId("OUT".into())),
            }],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        wayland.dispatch().unwrap();

        wayland
            .client
            .save_still(7, "a", "/nowhere/a.png".into(), None);

        let reasons: Vec<_> = wayland
            .take_ended()
            .into_iter()
            .map(|ended| match ended {
                Ended::Capture { request, outcome } => {
                    assert_eq!(request, 1);
                    ("capture", outcome.err().map(|f| f.reason))
                }
                Ended::Save { request, outcome } => {
                    assert_eq!(request, 7);
                    ("save", outcome.err().map(|f| f.reason))
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            reasons,
            [
                ("capture", Some(CaptureFailureReason::NotSupported)),
                ("save", Some(CaptureFailureReason::NotReady))
            ]
        );
        assert!(!capturing(&wayland));
    }

    #[tokio::test]
    async fn a_target_that_is_not_there_is_not_scheduled() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            previews: vec![CaptureTarget::Output(OutputId("NOWHERE".into()))],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();

        wayland.apply(&mut demand);

        assert_eq!(wayland.deadline(), None, "nothing to take a frame of");
    }

    #[tokio::test]
    async fn a_copy_lands_although_the_still_was_discarded_before_it_was_encoded() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.stills.push(Kept {
            name: "a".into(),
            pixels: still(1),
        });

        wayland.client.copy_still(1, "a", None);
        wayland.client.stop_capture();

        let finished = tokio::time::timeout(Duration::from_secs(5), wayland.captures.recv())
            .await
            .expect("the copy never ended");
        assert!(matches!(finished, Some(Finished::Encoded { .. })));
    }

    #[tokio::test]
    async fn a_copy_needs_no_read_of_the_clipboard_and_fails_only_where_there_is_no_protocol() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.stills.push(Kept {
            name: "a".into(),
            pixels: still(1),
        });

        wayland.client.copy_still(1, "a", None);

        let finished = tokio::time::timeout(Duration::from_secs(5), wayland.captures.recv())
            .await
            .expect("the copy never ended")
            .expect("a result");
        wayland.capture_finished(finished);
        let ended = wayland.take_ended();
        let [
            Ended::Copy {
                request: 1,
                outcome,
            },
        ] = &ended[..]
        else {
            panic!("{ended:?}");
        };
        let failure = outcome.as_ref().expect_err("a reason");
        assert_eq!(failure.reason, CaptureFailureReason::Write);
        assert!(
            failure.detail.contains("data control"),
            "{}",
            failure.detail
        );
    }

    #[tokio::test]
    async fn finished_work_is_joined_so_the_set_does_not_grow_with_the_frames() {
        let compositor = EmptyCompositor::start();
        let directory = tempfile::tempdir().unwrap();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.stills.push(Kept {
            name: "a".into(),
            pixels: still(1),
        });
        for round in 0..30 {
            let file = directory.path().join(format!("{round}.png"));
            wayland.client.save_still(round, "a", file, None);
            // the task sends its outcome in its last poll, so the next save finds it finished
            let saved = tokio::time::timeout(Duration::from_secs(10), wayland.captures.recv())
                .await
                .expect("the still is saved");
            assert!(matches!(
                saved,
                Some(Finished::Saved { outcome: Ok(_), .. })
            ));
        }
        let live = wayland.client.capture.as_ref().expect("capture is live");
        assert!(live.work.len() <= 2, "{} entries held", live.work.len());
    }

    fn output(name: &str) -> CaptureTarget {
        CaptureTarget::Output(OutputId(name.into()))
    }

    fn request(number: u64, name: &str) -> CaptureRequest {
        CaptureRequest {
            number,
            name: name.into(),
            target: output("OUT"),
        }
    }

    fn captures_ended(wayland: &mut Wayland) -> Vec<(u64, Option<CaptureFailureReason>)> {
        wayland
            .take_ended()
            .into_iter()
            .filter_map(|ended| match ended {
                Ended::Capture { request, outcome } => {
                    Some((request, outcome.err().map(|failure| failure.reason)))
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn each_capture_ends_with_its_own_number() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into(), "b".into()],
            captures: vec![request(4, "a"), request(7, "b")],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();

        wayland.apply(&mut demand);

        let mut ended = captures_ended(&mut wayland);
        ended.sort_unstable_by_key(|(request, _)| *request);
        let reason = Some(CaptureFailureReason::NotSupported);
        assert_eq!(ended, [(4, reason), (7, reason)]);
        assert_eq!(demand.captures_taken, 7);
    }

    #[tokio::test]
    async fn a_capture_of_a_name_replaces_the_one_that_waits_for_its_name() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into(), "b".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);

        wayland.client.request_still(1, "a", output("OUT"));
        wayland.client.request_still(2, "b", output("OUT"));
        wayland.client.request_still(3, "a", output("OUT"));

        assert_eq!(
            captures_ended(&mut wayland),
            [(1, Some(CaptureFailureReason::Failed))]
        );
        let live = wayland.client.capture.as_ref().expect("capture is live");
        let waiting: Vec<_> = live
            .queue
            .iter()
            .map(|queued| queued.still.request)
            .collect();
        assert_eq!(waiting, [2, 3]);
    }

    #[tokio::test]
    async fn stills_of_two_names_are_held_side_by_side_and_a_discard_keeps_the_other() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into(), "b".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        for (name, value) in [("a", 1), ("b", 2)] {
            live.stills.push(Kept {
                name: name.into(),
                pixels: still(value),
            });
        }

        wayland
            .client
            .capture_command(&Command::DiscardStill("a".into()));

        assert!(wayland.client.held_still("a").is_none());
        assert!(wayland.client.held_still("b").is_some());
        assert!(wayland.client.held_still("unknown").is_none());
    }

    #[tokio::test]
    async fn a_still_is_replaced_in_its_name_and_kept_while_asked() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.stills.push(Kept {
            name: "a".into(),
            pixels: still(1),
        });
        // a newer capture of the name is on its way: the older still isn't saved or copied
        live.queue.push(Queued {
            still: Named {
                request: 9,
                name: "a".into(),
            },
            target: output("OUT"),
            until: Instant::now() + Duration::from_secs(60),
        });
        assert!(wayland.client.held_still("a").is_none());
        wayland.client.capture.as_mut().unwrap().queue.clear();
        assert!(wayland.client.held_still("a").is_some());

        // a window that doesn't ask any more, and no request holds it: it goes
        demand.stills.clear();
        wayland.apply(&mut demand);
        assert!(wayland.client.held_still("a").is_none());
    }

    #[tokio::test]
    async fn dropping_a_still_ends_its_waiting_capture_failed() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        wayland.client.request_still(5, "a", output("OUT"));

        wayland.client.drop_still("a");

        assert_eq!(
            captures_ended(&mut wayland),
            [(5, Some(CaptureFailureReason::Failed))]
        );
    }

    #[tokio::test]
    async fn a_capture_that_never_landed_ends_failed_when_nothing_wants_capture() {
        let compositor = EmptyCompositor::start();
        let mut demand = Demand {
            stills: vec!["a".into(), "b".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        wayland.client.request_still(1, "a", output("OUT"));
        wayland.client.request_still(2, "b", output("OUT"));

        let mut nothing = Demand::default();
        wayland.apply(&mut nothing);

        let mut ended = captures_ended(&mut wayland);
        ended.sort_unstable_by_key(|(request, _)| *request);
        let failed = Some(CaptureFailureReason::Failed);
        assert_eq!(ended, [(1, failed), (2, failed)]);
    }

    #[tokio::test]
    async fn saved_path_is_the_latest_saves_though_an_older_one_ends_last() {
        let compositor = EmptyCompositor::start();
        let directory = tempfile::tempdir().unwrap();
        let mut demand = Demand {
            stills: vec!["a".into()],
            ..Demand::default()
        };
        let mut wayland = Wayland::connect(&compositor.socket).await.unwrap();
        wayland.apply(&mut demand);
        let live = wayland.client.capture.as_mut().expect("capture is live");
        live.stills.push(Kept {
            name: "a".into(),
            pixels: still(1),
        });
        let (older, newer) = (
            directory.path().join("1.png"),
            directory.path().join("2.png"),
        );
        wayland.client.save_still(1, "a", older.clone(), None);
        wayland.client.save_still(2, "a", newer.clone(), None);
        let mut done = Vec::new();
        for _ in 0..2 {
            let finished = tokio::time::timeout(Duration::from_secs(10), wayland.captures.recv())
                .await
                .expect("the save ended")
                .expect("a result");
            done.push(finished);
        }
        done.sort_by_key(|finished| match finished {
            Finished::Saved { request, .. } => std::cmp::Reverse(*request),
            _ => std::cmp::Reverse(0),
        });

        // the newer save ends first, the older after it
        for finished in done {
            wayland.capture_finished(finished);
        }

        let live = wayland.client.capture.as_ref().expect("capture is live");
        assert_eq!(live.saved.as_deref(), Some(newer.as_path()));
    }

    fn still(value: u8) -> Pixels {
        Pixels::new(2, 2, &[value; 16]).unwrap()
    }

    #[test]
    fn saving_replaces_a_symlink_instead_of_following_it() {
        use std::os::unix::fs::{MetadataExt as _, symlink};

        let directory = tempfile::tempdir().unwrap();
        let precious = directory.path().join("precious");
        std::fs::write(&precious, "the user's file").unwrap();
        let path = directory.path().join("screenshot.png");
        symlink(&precious, &path).unwrap();

        write_file(&path, &still(1), None).unwrap();

        assert_eq!(
            std::fs::read_to_string(&precious).unwrap(),
            "the user's file"
        );
        let saved = std::fs::symlink_metadata(&path).unwrap();
        assert!(saved.is_file() && saved.mode() & 0o777 == 0o600);
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn saving_over_a_file_replaces_it_with_one_only_the_owner_reads() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("screenshot.png");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();

        write_file(&path, &still(2), None).unwrap();

        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let names: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["screenshot.png"], "no temporary file is left");
    }

    #[test]
    fn a_save_creates_the_directories_it_needs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("Pictures")
            .join("Screenshots")
            .join("a.png");
        write_file(&path, &still(3), None).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_save_that_fails_leaves_nothing_behind() {
        let directory = tempfile::tempdir().unwrap();
        // the directory can't be made: a file is in its way
        let file = directory.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(write_file(&file.join("a.png"), &still(3), None).is_err());
        // the name is a directory: the rename fails, and the temporary file goes
        let taken = directory.path().join("taken");
        std::fs::create_dir(&taken).unwrap();
        assert!(write_file(&taken, &still(3), None).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_target_has_a_row_before_its_frame_and_keeps_its_frame_in_the_order_wanted() {
        let output = |name: &str| CaptureTarget::Output(OutputId(name.into()));
        let held = [Shot {
            target: output("B"),
            pixels: Some(Pixels::new(1, 1, &[7; 4]).unwrap()),
            source_width: 10,
            source_height: 10,
        }];
        let rows = rows(&[output("A"), output("B"), output("C")], &held);
        let shown: Vec<_> = rows
            .iter()
            .map(|row| (row.target.clone(), row.pixels.is_some()))
            .collect();
        assert_eq!(
            shown,
            [
                (output("A"), false),
                (output("B"), true),
                (output("C"), false)
            ]
        );
        assert_eq!((rows[0].source_width, rows[0].source_height), (0, 0));
        assert_eq!(rows[1].source_width, 10);
    }
}
