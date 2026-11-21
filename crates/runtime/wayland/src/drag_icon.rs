//! The icon that follows the pointer during a drag out of a window: the `DragArea`'s `drag-image`
//! as one `wl_shm` buffer on a surface of its own, which the compositor draws at the pointer.
//!
//! A big image costs a pool as big, for as long as the drag lasts, so one over [`MAX_SIZE`] on a
//! side makes no icon; the drag goes on without one. The compositor gives the surface its role
//! when the drag starts.

use i_slint_core::graphics::{Image, IntSize, Rgba8Pixel};
use smithay_client_toolkit::{
    compositor::CompositorState,
    shm::{
        Shm,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::{
    Proxy, QueueHandle,
    protocol::{wl_shm::Format, wl_surface::WlSurface},
};

use crate::{scale::to_i32, state::State};

/// The most an icon is, in pixels, wide and high.
pub(crate) const MAX_SIZE: u32 = 256;

/// The size an icon of an image of `size` has: `None` for an empty image, which draws nothing,
/// and for one over [`MAX_SIZE`].
pub(crate) fn icon_size(size: IntSize) -> Option<(u32, u32)> {
    let fits = |side: u32| (1..=MAX_SIZE).contains(&side);
    (fits(size.width) && fits(size.height)).then_some((size.width, size.height))
}

/// A premultiplied pixel as `wl_shm`'s `argb8888` has it in memory: blue, green, red, alpha.
pub(crate) fn argb(pixel: Rgba8Pixel) -> [u8; 4] {
    [pixel.b, pixel.g, pixel.r, pixel.a]
}

/// An icon while the drag lasts; dropping it destroys the surface and frees the buffer.
#[derive(Debug)]
pub(crate) struct DragIcon {
    surface: WlSurface,
    // the compositor reads the buffer until the surface is destroyed
    _buffer: Buffer,
    _pool: SlotPool,
}

impl DragIcon {
    /// The icon of `image`, drawn at `offset` from the pointer, committed and ready to be given to
    /// the compositor; `None` when the image makes none or the buffer can't be made.
    pub(crate) fn new(
        compositor: &CompositorState,
        shm: &Shm,
        qh: &QueueHandle<State>,
        image: &Image,
        offset: (i32, i32),
    ) -> Option<Self> {
        let (width, height) = icon_size(image.size())?;
        let pixels = image.to_rgba8_premultiplied()?;
        let stride = width.checked_mul(4)?;
        let mut pool = SlotPool::new(stride.checked_mul(height)? as usize, shm).ok()?;
        let (buffer, canvas) = pool
            .create_buffer(
                to_i32(width),
                to_i32(height),
                to_i32(stride),
                Format::Argb8888,
            )
            .ok()?;
        let (targets, _) = canvas.as_chunks_mut::<4>();
        for (target, pixel) in targets.iter_mut().zip(pixels.as_slice()) {
            *target = argb(*pixel);
        }
        // Slint draws the image at the pointer minus the offset: the surface sits there
        // from the pointer's hot spot
        let (x, y) = (offset.0.checked_neg()?, offset.1.checked_neg()?);
        let surface = compositor.create_surface(qh);
        if buffer.attach_to(&surface).is_err() {
            surface.destroy();
            return None;
        }
        if surface.version() >= 5 {
            surface.offset(x, y);
        } else {
            surface.attach(Some(buffer.wl_buffer()), x, y);
        }
        surface.damage_buffer(0, 0, to_i32(width), to_i32(height));
        surface.commit();
        Some(Self {
            surface,
            _buffer: buffer,
            _pool: pool,
        })
    }

    pub(crate) fn surface(&self) -> &WlSurface {
        &self.surface
    }
}

impl Drop for DragIcon {
    fn drop(&mut self) {
        self.surface.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_up_to_the_most_has_an_icon_of_its_size() {
        assert_eq!(icon_size(IntSize::new(1, 1)), Some((1, 1)));
        assert_eq!(icon_size(IntSize::new(256, 256)), Some((256, 256)));
        assert_eq!(icon_size(IntSize::new(40, 256)), Some((40, 256)));
    }

    #[test]
    fn an_empty_or_a_big_image_has_none() {
        assert_eq!(icon_size(IntSize::new(0, 0)), None);
        assert_eq!(icon_size(IntSize::new(10, 0)), None);
        assert_eq!(icon_size(IntSize::new(257, 10)), None);
        assert_eq!(icon_size(IntSize::new(10, 257)), None);
        assert_eq!(icon_size(IntSize::new(u32::MAX, u32::MAX)), None);
    }

    #[test]
    fn a_pixel_is_in_the_order_the_buffer_has_it() {
        let pixel = Rgba8Pixel {
            r: 1,
            g: 2,
            b: 3,
            a: 4,
        };
        assert_eq!(argb(pixel), [3, 2, 1, 4]);
    }
}
