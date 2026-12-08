//! The live sample's frames: one `wlr-screencopy` frame of a small box of an output at a time,
//! in a slot and a pool of their own beside the capture's job, because a copy that waits for
//! damage there would hold up the stills and the previews, and no deadline cuts it short.
//!
//! The frame is a few kilobytes, so it is read and made into the square on the services thread.
//! Which frame is asked for when is [`Sampler`]'s; the box and the square are in
//! [`sample`](crate::sample).

use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

use atria_core::Pixels;
use tracing::{debug, warn};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, Flags, ZwlrScreencopyFrameV1,
};

use super::Client;
use super::capture::Pool;
use super::output_management::LiveOutputs;
use crate::command::Command;
use crate::frames::{self, Layout, PixelFormat};
use crate::sample::{self, Plan, Point, Sampler, Step};
use crate::state::Transform;

/// The most a frame of the sample may hold, in bytes: what the compositor announces is untrusted,
/// and a box of 64 pixels is a few kilobytes at any scale.
const MAX_FRAME_BYTES: usize = 1 << 20;

/// The frame of the sample that is in flight, with its objects.
struct InFlight {
    id: u64,
    proxy: ZwlrScreencopyFrameV1,
    buffer: Option<WlBuffer>,
    layout: Option<Layout>,
    y_inverted: bool,
    plan: Plan,
    transform: Transform,
    /// Whether the copy waits for the output to change.
    damage: bool,
}

impl InFlight {
    /// Lets go of the frame and its buffer. A frame the compositor is still writing is let go
    /// too: the pool outlives it, and a late write lands in memory nobody reads.
    fn destroy(self) {
        self.proxy.destroy();
        if let Some(buffer) = self.buffer {
            buffer.destroy();
        }
    }
}

/// The user data of a sample frame: its number, which tells it from one that was let go.
#[derive(Debug, Clone, Copy)]
pub(super) struct SampleId(u64);

#[derive(Default)]
pub(super) struct Sampling {
    sampler: Sampler,
    frame: Option<InFlight>,
    pool: Option<Pool>,
    next: u64,
    /// The square shown now; a frame of equal pixels changes nothing.
    shown: Option<Pixels>,
}

impl Sampling {
    pub(super) fn shown(&self) -> Option<Pixels> {
        self.shown.clone()
    }
}

impl Client {
    /// Moves the sample to a new point, and takes the frame of it at once unless one is on its way.
    pub(super) fn sample_command(&mut self, command: &Command) {
        let Command::SampleAt { output, x, y, size } = command else {
            return;
        };
        let point = Point::new(output.clone(), *x, *y, *size);
        if self.sampling.sampler.set_point(point) {
            self.pump_sample();
        }
    }

    /// Whether a window reads the sample. Not reading lets go of the frame, the pool and the
    /// square.
    pub(super) fn follow_sample(&mut self, followed: bool) {
        if self.sampling.sampler.follow(followed) && !followed {
            self.release_sample();
        }
    }

    /// Ends the sample's use of the connection, as when nothing is captured any more.
    pub(super) fn cancel_sample(&mut self) {
        self.sampling.sampler.follow(false);
        self.release_sample();
    }

    fn release_sample(&mut self) {
        if let Some(frame) = self.sampling.frame.take() {
            frame.destroy();
        }
        if let Some(pool) = self.sampling.pool.take() {
            pool.wl.destroy();
        }
        self.sampling.shown = None;
    }

    /// Asks for the next frame, if the sampler says it is time.
    pub(super) fn pump_sample(&mut self) {
        let Some(point) = self.sampling.sampler.wanted().cloned() else {
            return;
        };
        let geometry = self
            .management
            .as_ref()
            .and_then(|live| live.book.geometry_of(&point.output));
        if self.sampling.sampler.observe(geometry)
            && let Some(frame) = self.sampling.frame.take()
        {
            frame.destroy();
        }
        let damage = match self.sampling.sampler.step() {
            Step::Wait => return,
            Step::Start { damage } => damage,
            Step::Replace => {
                if let Some(frame) = self.sampling.frame.take() {
                    frame.destroy();
                }
                self.sampling.sampler.cancelled();
                false
            }
        };
        let Some(manager) = self
            .capture
            .as_ref()
            .filter(|live| live.shm.is_some())
            .and_then(|live| live.screencopy.clone())
        else {
            return;
        };
        // an output the compositor has listed and this isn't one of, or that is off, has no pixels
        let output = self
            .outputs
            .values()
            .find(|output| output.name.as_deref() == Some(point.output.as_str()))
            .map(|output| output.proxy.clone());
        let (Some(geometry), Some(output)) = (geometry, output) else {
            if self.management.as_ref().is_some_and(LiveOutputs::listed) {
                self.show_blank(point.size);
            }
            return;
        };
        let Some(plan) = sample::plan(geometry, &point) else {
            self.show_blank(point.size);
            return;
        };
        let id = self.sampling.next;
        self.sampling.next = id.wrapping_add(1);
        let [x, y, width, height] = plan.region;
        let proxy =
            manager.capture_output_region(0, &output, x, y, width, height, &self.qh, SampleId(id));
        debug!(id, damage, "sample frame asked for");
        self.sampling.frame = Some(InFlight {
            id,
            proxy,
            buffer: None,
            layout: None,
            y_inverted: false,
            plan,
            transform: geometry.transform,
            damage,
        });
        self.sampling.sampler.started(point, damage);
    }

    /// The square of a point none of whose pixels is on the output: all transparent.
    fn show_blank(&mut self, side: u32) {
        let bytes = usize::try_from(side).unwrap_or(1).pow(2) * 4;
        if let Some(pixels) = Pixels::new(side, side, &vec![0; bytes]) {
            self.show_sample(pixels);
        }
    }

    fn show_sample(&mut self, pixels: Pixels) {
        if self.sampling.shown.as_ref() == Some(&pixels) {
            return;
        }
        self.sampling.shown = Some(pixels);
        self.refresh_capture();
    }

    /// The frame has told its buffer: make the buffer and ask for the copy.
    fn sample_copy(&mut self, id: u64) {
        let Some(frame) = self.sampling.frame.as_ref().filter(|frame| frame.id == id) else {
            return;
        };
        let (wanted, layout) = (frame.plan.buffer, frame.layout);
        let Some(layout) = layout else {
            self.sample_failed(id, "the compositor offers no format that can be read");
            return;
        };
        if (layout.width, layout.height) != wanted {
            debug!(?wanted, made = ?(layout.width, layout.height), "the frame has another size than predicted");
        }
        let bytes = layout
            .stride
            .checked_mul(usize::try_from(layout.height).unwrap_or(usize::MAX))
            .filter(|bytes| *bytes <= MAX_FRAME_BYTES);
        let Some(bytes) = bytes else {
            self.sample_failed(id, "the frame is too large");
            return;
        };
        let Some(shm) = self.capture.as_ref().and_then(|live| live.shm.clone()) else {
            self.sample_failed(id, "the compositor has no shared memory");
            return;
        };
        let room = match &mut self.sampling.pool {
            Some(pool) => pool.grow(bytes),
            none @ None => Pool::new(&shm, &self.qh, bytes).map(|pool| {
                *none = Some(pool);
            }),
        };
        let to_i32 = |value: u32| i32::try_from(value).ok();
        let buffer = room.ok().and_then(|()| {
            let pool = self.sampling.pool.as_ref()?;
            Some(pool.wl.create_buffer(
                0,
                to_i32(layout.width)?,
                to_i32(layout.height)?,
                i32::try_from(layout.stride).ok()?,
                layout.format.wire(),
                &self.qh,
                (),
            ))
        });
        let Some(buffer) = buffer else {
            self.sample_failed(id, "no memory for the frame");
            return;
        };
        if let Some(frame) = self.sampling.frame.as_mut() {
            if frame.damage {
                frame.proxy.copy_with_damage(&buffer);
            } else {
                frame.proxy.copy(&buffer);
            }
            frame.buffer = Some(buffer);
        } else {
            buffer.destroy();
        }
    }

    /// The frame is in the pool: make the square of it, show it unless it is the one shown, and
    /// ask for the next.
    fn sample_ready(&mut self, id: u64) {
        let Some(frame) = self.sampling.frame.take_if(|frame| frame.id == id) else {
            return;
        };
        let file = self
            .sampling
            .pool
            .as_ref()
            .map(|pool| Arc::clone(&pool.file));
        let pixels = frame.layout.zip(file).and_then(|(layout, file)| {
            let (rgba, width, height) =
                frames::render(layout, (layout.width, layout.height), |offset, buffer| {
                    file.read_exact_at(buffer, offset)
                })
                .ok()?;
            sample::compose(
                &frame.plan,
                frame.transform,
                frame.y_inverted,
                rgba,
                width,
                height,
            )
        });
        frame.destroy();
        if let Some(pixels) = pixels {
            self.sampling.sampler.arrived();
            self.show_sample(pixels);
        } else {
            self.sampling.sampler.failed();
            warn!("a sample frame could not be read");
        }
        self.pump_sample();
    }

    /// The frame can't be made: it isn't asked for again until the point moves.
    fn sample_failed(&mut self, id: u64, reason: &str) {
        let Some(frame) = self.sampling.frame.take_if(|frame| frame.id == id) else {
            return;
        };
        frame.destroy();
        self.sampling.sampler.failed();
        warn!(reason, "a sample frame failed");
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, SampleId> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        id: &SampleId,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.capture.count();
        let id = id.0;
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let readable = format.into_result().ok().and_then(PixelFormat::from_wire);
                if let (Some(frame), Some(format)) = (
                    state.sampling.frame.as_mut().filter(|frame| frame.id == id),
                    readable,
                ) && frame.layout.is_none()
                {
                    frame.layout = Some(Layout {
                        width,
                        height,
                        stride: usize::try_from(stride).unwrap_or(usize::MAX),
                        format,
                    });
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => state.sample_copy(id),
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                if let Some(frame) = state.sampling.frame.as_mut().filter(|frame| frame.id == id) {
                    frame.y_inverted = flags
                        .into_result()
                        .is_ok_and(|flags| flags.contains(Flags::YInvert));
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.sample_ready(id),
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.sample_failed(id, "the compositor could not capture it");
            }
            _ => {}
        }
    }
}
