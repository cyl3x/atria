//! The software renderer's side of a window: two `wl_shm` buffers, drawn to in turn.
//!
//! Slint's partial renderer, told the buffers swap, paints only what changed in the last two
//! frames; the compositor is told those rectangles as damage. A buffer is drawn to again only once
//! the compositor released it, so a frame waits for the release instead of waiting on the GPU.

use std::cell::{Cell, RefCell};

use slint::{
    PhysicalSize,
    platform::software_renderer::{PremultipliedRgbaColor, SoftwareRenderer, TargetPixel},
};
use smithay_client_toolkit::shm::{
    Shm,
    slot::{Buffer, SlotPool},
};
use wayland_client::protocol::{wl_shm::Format, wl_surface::WlSurface};

use crate::scale::to_i32;
use crate::window::Committed;

const BYTES_PER_PIXEL: usize = 4;
const STRIDE_UNIT: i32 = 4;

/// `wl_shm`'s `argb8888`, premultiplied, which every compositor offers: little-endian B, G, R, A.
#[derive(Clone, Copy)]
#[repr(C)]
struct Argb {
    blue: u8,
    green: u8,
    red: u8,
    alpha: u8,
}

impl TargetPixel for Argb {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let inverse = u16::from(u8::MAX - color.alpha);
        let over = |below: u8, above: u8| {
            let kept = u8::try_from(u16::from(below) * inverse / 255).unwrap_or(u8::MAX);
            kept.saturating_add(above)
        };
        self.red = over(self.red, color.red);
        self.green = over(self.green, color.green);
        self.blue = over(self.blue, color.blue);
        self.alpha = over(self.alpha, color.alpha);
    }

    fn from_rgb(red: u8, green: u8, blue: u8) -> Self {
        Self {
            blue,
            green,
            red,
            alpha: u8::MAX,
        }
    }

    fn background() -> Self {
        Self {
            blue: 0,
            green: 0,
            red: 0,
            alpha: 0,
        }
    }
}

struct Buffers {
    pool: SlotPool,
    /// Two, each for `size`; drawn to alternately.
    pair: [Buffer; 2],
}

/// The buffers of one window while it is shown.
pub(crate) struct ShmTarget {
    buffers: RefCell<Option<Buffers>>,
    size: Cell<PhysicalSize>,
    /// Which of the pair is drawn to next.
    next: Cell<usize>,
}

impl ShmTarget {
    pub(crate) fn new() -> Self {
        Self {
            buffers: RefCell::new(None),
            size: Cell::new(PhysicalSize::new(0, 0)),
            next: Cell::new(0),
        }
    }

    /// Whether the buffer for the next frame is free; before the first frame, which makes the
    /// buffers, it is.
    pub(crate) fn is_free(&self) -> bool {
        self.buffers
            .borrow_mut()
            .as_mut()
            .is_none_or(|Buffers { pool, pair }| {
                pair.get(self.next.get())
                    .is_some_and(|buffer| buffer.canvas(pool).is_some())
            })
    }

    /// Whether `size` is new, in which case it drops the buffers: the next frame makes ones of
    /// that size.
    pub(crate) fn resize(&self, size: PhysicalSize) -> bool {
        if self.size.replace(size) == size {
            return false;
        }
        self.release();
        true
    }

    pub(crate) fn release(&self) {
        *self.buffers.borrow_mut() = None;
        self.next.set(0);
    }

    /// Draws what changed into the next buffer and commits it with its damage. `Nothing` when
    /// nothing was committed: the size is 0, the compositor still holds the buffer, or it can't be
    /// attached.
    ///
    /// # Errors
    ///
    /// When the buffers can't be made.
    pub(crate) fn present(
        &self,
        shm: &Shm,
        surface: &WlSurface,
        renderer: &SoftwareRenderer,
    ) -> Result<Committed, crate::Error> {
        let size = self.size.get();
        let (width, height) = (size.width as usize, size.height as usize);
        if width == 0 || height == 0 {
            return Ok(Committed::Nothing);
        }
        let mut slot = self.buffers.borrow_mut();
        if slot.is_none() {
            *slot = Some(make_buffers(shm, size)?);
        }
        let Some(Buffers { pool, pair }) = &mut *slot else {
            return Ok(Committed::Nothing);
        };
        let index = self.next.get();
        let Some(buffer) = pair.get(index) else {
            return Ok(Committed::Nothing);
        };
        let Some(canvas) = buffer.canvas(pool) else {
            return Ok(Committed::Nothing);
        };
        // SAFETY: `Argb` is four bytes of alignment 1 and any bytes are valid values of it, so
        // the whole canvas reinterprets without a prefix or suffix.
        let (_, pixels, _) = unsafe { canvas.align_to_mut::<Argb>() };
        let region = renderer.render(pixels, width);
        if buffer.attach_to(surface).is_err() {
            return Ok(Committed::Nothing);
        }
        let mut committed = Committed::Unchanged;
        for (origin, size) in region.iter() {
            surface.damage_buffer(origin.x, origin.y, to_i32(size.width), to_i32(size.height));
            if size.width > 0 && size.height > 0 {
                committed = Committed::Changed;
            }
        }
        surface.commit();
        self.next.set(1 - index);
        Ok(committed)
    }
}

fn make_buffers(shm: &Shm, size: PhysicalSize) -> Result<Buffers, crate::Error> {
    let (width, height) = (to_i32(size.width), to_i32(size.height));
    let stride = width.saturating_mul(STRIDE_UNIT);
    let bytes = (size.width as usize)
        .saturating_mul(size.height as usize)
        .saturating_mul(BYTES_PER_PIXEL);
    let mut pool = SlotPool::new(bytes.saturating_mul(2), shm).map_err(crate::Error::shm)?;
    let mut make = || {
        pool.create_buffer(width, height, stride, Format::Argb8888)
            .map(|(buffer, _)| buffer)
            .map_err(crate::Error::shm)
    };
    let pair = [make()?, make()?];
    Ok(Buffers { pool, pair })
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn premultiplied(red: u8, green: u8, blue: u8, alpha: u8) -> PremultipliedRgbaColor {
        PremultipliedRgbaColor {
            red,
            green,
            blue,
            alpha,
        }
    }

    #[test]
    fn pixels_are_four_bytes_in_wl_shm_order() {
        assert_eq!(size_of::<Argb>(), BYTES_PER_PIXEL);
        let pixel = Argb::from_rgb(1, 2, 3);
        // SAFETY: `Argb` is four `u8`s, so reading it as four bytes is valid.
        let bytes: [u8; 4] = unsafe { std::mem::transmute(pixel) };
        assert_eq!(bytes, [3, 2, 1, 255]);
    }

    #[test]
    fn translucent_color_blends_over_opaque_pixel() {
        let mut pixel = Argb::from_rgb(200, 100, 0);
        // half-transparent white, premultiplied
        pixel.blend(premultiplied(128, 128, 128, 128));
        assert_eq!((pixel.red, pixel.green, pixel.blue), (227, 177, 128));
        assert_eq!(pixel.alpha, 255);
    }

    #[test]
    fn opaque_color_replaces_and_blend_never_overflows() {
        let mut pixel = Argb::background();
        pixel.blend(premultiplied(255, 255, 255, 255));
        assert_eq!((pixel.red, pixel.alpha), (255, 255));
        pixel.blend(premultiplied(255, 255, 255, 255));
        assert_eq!((pixel.green, pixel.blue, pixel.alpha), (255, 255, 255));
    }
}
