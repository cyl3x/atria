//! What becomes of a captured frame: the format it arrives in, the size it is wanted at, the
//! orientation, a region of it, and its PNG. Plain functions over bytes, so they are tested
//! without a compositor; the Wayland side is in `client/capture.rs`.
//!
//! Frames are read from the shared-memory file in bands, never whole, so scaling a 4K frame down
//! to a preview costs a preview's memory and a band's, not a copy of the frame.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_shm::Format;

use crate::state::{CaptureTarget, Region, Transform};

/// How much of a frame is read at once.
const BAND_BYTES: usize = 1 << 20;

/// The shortest time between two takes of a preview: capture is expensive.
pub(crate) const MIN_INTERVAL: Duration = Duration::from_millis(100);

/// The interval when no ask names one: a take of a target that isn't live is retried after it
/// when it failed.
pub(crate) const DEFAULT_INTERVAL: Duration = Duration::from_secs(1);

/// The box previews are scaled to while no ask names a size.
pub(crate) const DEFAULT_PREVIEW: (u32, u32) = (320, 180);

/// A shared-memory pixel format the service can read: four bytes a pixel, little-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PixelFormat {
    Xrgb8888,
    Argb8888,
    Xbgr8888,
    Abgr8888,
    Xrgb2101010,
    Xbgr2101010,
}

impl PixelFormat {
    /// The first of `offered` the service reads, preferring the cheapest to convert.
    pub(crate) fn choose(offered: &[Format]) -> Option<Self> {
        [
            Self::Xrgb8888,
            Self::Argb8888,
            Self::Xbgr8888,
            Self::Abgr8888,
            Self::Xrgb2101010,
            Self::Xbgr2101010,
        ]
        .into_iter()
        .find(|ours| offered.contains(&ours.wire()))
    }

    pub(crate) fn from_wire(format: Format) -> Option<Self> {
        match format {
            Format::Xrgb8888 => Some(Self::Xrgb8888),
            Format::Argb8888 => Some(Self::Argb8888),
            Format::Xbgr8888 => Some(Self::Xbgr8888),
            Format::Abgr8888 => Some(Self::Abgr8888),
            Format::Xrgb2101010 => Some(Self::Xrgb2101010),
            Format::Xbgr2101010 => Some(Self::Xbgr2101010),
            _ => None,
        }
    }

    pub(crate) fn wire(self) -> Format {
        match self {
            Self::Xrgb8888 => Format::Xrgb8888,
            Self::Argb8888 => Format::Argb8888,
            Self::Xbgr8888 => Format::Xbgr8888,
            Self::Abgr8888 => Format::Abgr8888,
            Self::Xrgb2101010 => Format::Xrgb2101010,
            Self::Xbgr2101010 => Format::Xbgr2101010,
        }
    }

    /// One pixel as premultiplied RGBA, 8 bits a channel: what `wl_shm` formats with alpha hold
    /// already, and what the library's images are.
    fn pixel(self, bytes: [u8; 4]) -> [u8; 4] {
        let [b0, b1, b2, b3] = bytes;
        match self {
            Self::Xrgb8888 => [b2, b1, b0, 255],
            Self::Argb8888 => [b2, b1, b0, b3],
            Self::Xbgr8888 => [b0, b1, b2, 255],
            Self::Abgr8888 => [b0, b1, b2, b3],
            Self::Xrgb2101010 | Self::Xbgr2101010 => {
                let word = u32::from_le_bytes(bytes);
                let low = narrow(word);
                let mid = narrow(word >> 10);
                let high = narrow(word >> 20);
                match self {
                    Self::Xrgb2101010 => [high, mid, low, 255],
                    _ => [low, mid, high, 255],
                }
            }
        }
    }
}

/// The top 8 of the low 10 bits of `word`.
fn narrow(word: u32) -> u8 {
    u8::try_from((word & 0x3ff) >> 2).unwrap_or(u8::MAX)
}

/// How a frame lies in its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) format: PixelFormat,
}

/// The size of a `width` by `height` image scaled down to fit `max`, keeping its proportions,
/// and never scaled up. At least one pixel each way.
pub(crate) fn fit(width: u32, height: u32, max: (u32, u32)) -> (u32, u32) {
    let (max_width, max_height) = (max.0.max(1), max.1.max(1));
    if width <= max_width && height <= max_height {
        return (width.max(1), height.max(1));
    }
    let (width64, height64) = (u64::from(width), u64::from(height));
    let (scaled_width, scaled_height) =
        if width64 * u64::from(max_height) >= height64 * u64::from(max_width) {
            (
                u64::from(max_width),
                height64 * u64::from(max_width) / width64.max(1),
            )
        } else {
            (
                width64 * u64::from(max_height) / height64.max(1),
                u64::from(max_height),
            )
        };
    (
        u32::try_from(scaled_width).unwrap_or(max_width).max(1),
        u32::try_from(scaled_height).unwrap_or(max_height).max(1),
    )
}

/// Reads the frame as premultiplied RGBA scaled to `size`, with the width and height it has.
///
/// `size` is cut to the frame's own. A source pixel goes to the output pixel its position maps
/// to, and an output pixel is the mean of its sources. `read` fills a buffer from the frame's
/// bytes at an offset.
///
/// # Errors
///
/// What `read` returns, or an offset that doesn't fit.
pub(crate) fn render(
    layout: Layout,
    size: (u32, u32),
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> io::Result<(Vec<u8>, u32, u32)> {
    let (width, height) = (to_usize(layout.width), to_usize(layout.height));
    let (out_width, out_height) = (
        to_usize(size.0.min(layout.width).max(1)),
        to_usize(size.1.min(layout.height).max(1)),
    );
    let rows_per_band = (BAND_BYTES / layout.stride.max(1)).max(1);
    let mut band = vec![0_u8; rows_per_band.min(height) * layout.stride];
    let mut out = Vec::with_capacity(out_width * out_height * 4);

    let scaled = (out_width, out_height) != (width, height);
    let columns: Vec<usize> = (0..width).map(|x| x * out_width / width).collect();
    let mut widths = vec![0_u32; out_width];
    for column in &columns {
        if let Some(count) = widths.get_mut(*column) {
            *count += 1;
        }
    }
    let mut sums = vec![[0_u32; 4]; out_width];
    let mut rows_in_sums = 0_u32;
    let mut current_row = 0_usize;

    let mut first = 0_usize;
    while first < height {
        let rows = rows_per_band.min(height - first);
        let wanted = rows * layout.stride;
        let offset = u64::try_from(first * layout.stride)
            .map_err(|_cause| io::Error::other("frame offset out of range"))?;
        let chunk = band
            .get_mut(..wanted)
            .ok_or_else(|| io::Error::other("band too small"))?;
        read(offset, chunk)?;
        for (index, line) in chunk.chunks_exact(layout.stride).enumerate() {
            let pixels = line.get(..width * 4).unwrap_or_default();
            if !scaled {
                for bytes in pixels.as_chunks::<4>().0 {
                    out.extend(layout.format.pixel(*bytes));
                }
                continue;
            }
            let row = (first + index) * out_height / height;
            if row != current_row {
                flush_row(&mut out, &mut sums, &widths, rows_in_sums);
                rows_in_sums = 0;
                current_row = row;
            }
            rows_in_sums += 1;
            for (bytes, column) in pixels.as_chunks::<4>().0.iter().zip(&columns) {
                if let Some(cell) = sums.get_mut(*column) {
                    let rgba = layout.format.pixel(*bytes);
                    for (total, channel) in cell.iter_mut().zip(rgba) {
                        *total += u32::from(channel);
                    }
                }
            }
        }
        first += rows;
    }
    if scaled {
        flush_row(&mut out, &mut sums, &widths, rows_in_sums);
    }
    Ok((
        out,
        size.0.min(layout.width).max(1),
        size.1.min(layout.height).max(1),
    ))
}

/// Appends the mean of each output pixel's sources to `out`, and clears the sums.
fn flush_row(out: &mut Vec<u8>, sums: &mut [[u32; 4]], widths: &[u32], rows: u32) {
    for (sum, columns) in sums.iter_mut().zip(widths) {
        let count = (columns * rows).max(1);
        for channel in *sum {
            out.push(u8::try_from(channel / count).unwrap_or(u8::MAX));
        }
        *sum = [0; 4];
    }
}

fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// `rgba` turned the way the compositor says it turned the frame, back: the frame as the display
/// shows it, and its new width and height.
pub(crate) fn upright(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    applied: Transform,
) -> (Vec<u8>, u32, u32) {
    let undo = match applied {
        Transform::Rotated90 => Transform::Rotated270,
        Transform::Rotated270 => Transform::Rotated90,
        // the others turn into themselves: 180 degrees and every flip is its own inverse
        other => other,
    };
    transformed(rgba, width, height, undo)
}

/// `rgba` as `transform` shows it, as `wl_output.transform` defines the turns.
fn transformed(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    transform: Transform,
) -> (Vec<u8>, u32, u32) {
    if transform == Transform::Normal {
        return (rgba, width, height);
    }
    let (w, h) = (to_usize(width), to_usize(height));
    let (out_width, out_height) = if transform.swaps_axes() {
        (height, width)
    } else {
        (width, height)
    };
    let out_w = to_usize(out_width);
    let mut out = vec![0_u8; rgba.len()];
    for (index, pixel) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % w.max(1), index / w.max(1));
        let (to_x, to_y) = match transform {
            Transform::Normal => (x, y),
            Transform::Rotated90 => (y, w - 1 - x),
            Transform::Rotated180 => (w - 1 - x, h - 1 - y),
            Transform::Rotated270 => (h - 1 - y, x),
            Transform::Flipped => (w - 1 - x, y),
            Transform::Flipped90 => (y, x),
            Transform::Flipped180 => (x, h - 1 - y),
            Transform::Flipped270 => (h - 1 - y, w - 1 - x),
        };
        let at = (to_y * out_w + to_x) * 4;
        if let Some(target) = out.get_mut(at..at + 4) {
            target.copy_from_slice(pixel);
        }
    }
    (out, out_width, out_height)
}

/// The part of a `width` by `height` image `region` covers, cut to the image; `None` when
/// nothing is left.
pub(crate) fn clamp(region: Region, width: u32, height: u32) -> Option<Region> {
    let x = region.x.min(width);
    let y = region.y.min(height);
    let clamped = Region {
        x,
        y,
        width: region.width.min(width - x),
        height: region.height.min(height - y),
    };
    (clamped.width > 0 && clamped.height > 0).then_some(clamped)
}

/// Writes `region` of premultiplied RGBA `rgba` (`width` pixels a row) as a PNG with straight
/// alpha. Fast compression: a screenshot is written once, and the time is the user's wait.
///
/// # Errors
///
/// When the region is outside the image, or `out` fails.
pub(crate) fn write_png(
    out: impl Write,
    rgba: &[u8],
    width: u32,
    region: Region,
) -> io::Result<()> {
    let stride = to_usize(width) * 4;
    let mut encoder = png::Encoder::new(out, region.width, region.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut header = encoder.write_header().map_err(io::Error::other)?;
    let mut stream = header.stream_writer().map_err(io::Error::other)?;
    let mut row = vec![0_u8; to_usize(region.width) * 4];
    for y in 0..to_usize(region.height) {
        let start = (to_usize(region.y) + y) * stride + to_usize(region.x) * 4;
        let source = rgba
            .get(start..start + row.len())
            .ok_or_else(|| io::Error::other("region outside the image"))?;
        for (to, from) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source.as_chunks::<4>().0)
        {
            *to = straight(*from);
        }
        stream.write_all(&row)?;
    }
    stream.finish().map_err(io::Error::other)?;
    header.finish().map_err(io::Error::other)
}

/// A premultiplied pixel with its alpha divided out again.
fn straight([red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
    if alpha == 255 {
        return [red, green, blue, alpha];
    }
    let divide = |channel: u8| {
        if alpha == 0 {
            0
        } else {
            u8::try_from((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha))
                .unwrap_or(u8::MAX)
        }
    };
    [divide(red), divide(green), divide(blue), alpha]
}

/// When the previews of each target are next due, one at a time: a live target at most once per
/// interval, any other once, when it first appears.
#[derive(Debug, Default)]
pub(crate) struct Schedule {
    slots: Vec<Slot>,
    live: Vec<CaptureTarget>,
    interval: Option<Duration>,
    /// Where the round robin goes on from.
    cursor: usize,
}

/// When a slot of a [`Schedule`] falls due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    /// Never taken: at once.
    Now,
    /// Live, or its last take failed: an interval after the last take.
    At(Instant),
    /// Taken once and not live: not again.
    Never,
}

#[derive(Debug)]
struct Slot {
    target: CaptureTarget,
    taken: Option<Instant>,
    /// Whether the last try failed: a target that isn't live is tried again after an interval.
    failed: bool,
}

impl Schedule {
    /// Makes `wanted` the targets, in order; a target that stays keeps when it was last taken.
    pub(crate) fn set_targets(&mut self, wanted: &[CaptureTarget]) {
        self.slots = wanted
            .iter()
            .map(|target| {
                let kept = self.slots.iter().find(|slot| slot.target == *target);
                Slot {
                    target: target.clone(),
                    taken: kept.and_then(|slot| slot.taken),
                    failed: kept.is_some_and(|slot| slot.failed),
                }
            })
            .collect();
        self.cursor = self.cursor.min(self.slots.len());
    }

    /// Makes `live` the targets that are kept current; a target that is no slot is ignored.
    pub(crate) fn set_live(&mut self, live: &[CaptureTarget]) {
        if self.live != live {
            self.live = live.to_vec();
        }
    }

    pub(crate) fn set_interval(&mut self, interval: Option<Duration>) {
        self.interval = interval;
    }

    /// Notes that taking `target` failed, so a target that isn't live is tried again.
    pub(crate) fn failed(&mut self, target: &CaptureTarget) {
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.target == *target) {
            slot.failed = true;
        }
    }

    fn interval(&self) -> Duration {
        self.interval.unwrap_or(DEFAULT_INTERVAL).max(MIN_INTERVAL)
    }

    /// When the slot falls due.
    fn due_at(&self, slot: &Slot, interval: Duration) -> Due {
        match slot.taken {
            None => Due::Now,
            Some(taken) if self.live.contains(&slot.target) || slot.failed => {
                Due::At(taken + interval)
            }
            Some(_) => Due::Never,
        }
    }

    /// The next target to take, after the last one, if one is due: it counts as taken `now`.
    pub(crate) fn next(&mut self, now: Instant) -> Option<CaptureTarget> {
        let interval = self.interval();
        let count = self.slots.len();
        let index = (0..count)
            .map(|offset| (self.cursor + offset) % count)
            .find(|index| {
                self.slots
                    .get(*index)
                    .map(|slot| self.due_at(slot, interval))
                    .is_some_and(|due| match due {
                        Due::Now => true,
                        Due::At(at) => now >= at,
                        Due::Never => false,
                    })
            })?;
        let slot = self.slots.get_mut(index)?;
        slot.taken = Some(now);
        slot.failed = false;
        self.cursor = (index + 1) % count;
        Some(slot.target.clone())
    }

    /// When the first target falls due; `None` when none ever does. Not after `now` when one is
    /// due.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let interval = self.interval();
        self.slots
            .iter()
            .filter_map(|slot| match self.due_at(slot, interval) {
                Due::Now => Some(Instant::now()),
                Due::At(at) => Some(at),
                Due::Never => None,
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{OutputId, ToplevelId};

    fn layout(width: u32, height: u32, stride: usize, format: PixelFormat) -> Layout {
        Layout {
            width,
            height,
            stride,
            format,
        }
    }

    fn reader(bytes: &[u8]) -> impl FnMut(u64, &mut [u8]) -> io::Result<()> + '_ {
        move |offset, buffer| {
            let offset = usize::try_from(offset).unwrap();
            buffer.copy_from_slice(&bytes[offset..offset + buffer.len()]);
            Ok(())
        }
    }

    #[test]
    fn formats_convert_to_premultiplied_rgba() {
        let bytes = [1, 2, 3, 4];
        assert_eq!(PixelFormat::Xrgb8888.pixel(bytes), [3, 2, 1, 255]);
        assert_eq!(PixelFormat::Argb8888.pixel(bytes), [3, 2, 1, 4]);
        assert_eq!(PixelFormat::Xbgr8888.pixel(bytes), [1, 2, 3, 255]);
        assert_eq!(PixelFormat::Abgr8888.pixel(bytes), [1, 2, 3, 4]);
        // red 1023, green 512, blue 0 in 2:10:10:10
        let word: u32 = (1023 << 20) | (512 << 10);
        assert_eq!(
            PixelFormat::Xrgb2101010.pixel(word.to_le_bytes()),
            [255, 128, 0, 255]
        );
        let word: u32 = 1023 | (512 << 10);
        assert_eq!(
            PixelFormat::Xbgr2101010.pixel(word.to_le_bytes()),
            [255, 128, 0, 255]
        );
    }

    #[test]
    fn the_cheapest_format_on_offer_is_chosen() {
        assert_eq!(
            PixelFormat::choose(&[Format::Abgr8888, Format::Argb8888, Format::Nv12]),
            Some(PixelFormat::Argb8888)
        );
        assert_eq!(
            PixelFormat::choose(&[Format::Xbgr2101010]),
            Some(PixelFormat::Xbgr2101010)
        );
        assert_eq!(PixelFormat::choose(&[Format::Nv12]), None);
    }

    #[test]
    fn a_frame_keeps_its_proportions_and_is_never_enlarged() {
        assert_eq!(fit(1920, 1080, (320, 180)), (320, 180));
        assert_eq!(fit(1920, 1080, (200, 200)), (200, 112));
        assert_eq!(fit(1080, 1920, (200, 200)), (112, 200));
        assert_eq!(fit(100, 50, (320, 180)), (100, 50));
        assert_eq!(fit(4000, 1, (10, 10)), (10, 1));
        assert_eq!(fit(10, 10, (0, 0)), (1, 1));
    }

    #[test]
    fn rendering_at_full_size_converts_each_pixel_and_skips_the_stride_padding() {
        // two pixels a row, stride 12: four bytes of padding
        let frame = [
            1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
            7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
        ];
        let (out, ..) = render(
            layout(2, 2, 12, PixelFormat::Xrgb8888),
            (2, 2),
            reader(&frame),
        )
        .unwrap();
        assert_eq!(
            out,
            [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
        );
    }

    #[test]
    fn scaling_averages_the_pixels_that_land_on_one() {
        // a 4x2 frame of single values, down to 2x1: each output is the mean of a 2x2 block
        let value = |v: u8| [v, v, v, 0];
        let frame: Vec<u8> = [10, 20, 100, 200, 30, 40, 100, 0]
            .into_iter()
            .flat_map(value)
            .collect();
        let (out, ..) = render(
            layout(4, 2, 16, PixelFormat::Xrgb8888),
            (2, 1),
            reader(&frame),
        )
        .unwrap();
        assert_eq!(out, [25, 25, 25, 255, 100, 100, 100, 255]);
    }

    #[test]
    fn scaling_reads_in_bands_and_gets_the_same_answer() {
        let (width, height) = (700_u32, 3000_u32);
        let stride = to_usize(width) * 4 + 8;
        let frame: Vec<u8> = (0..stride * to_usize(height))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        // more than one band: 3000 rows of 2808 bytes is over BAND_BYTES
        assert!(frame.len() > BAND_BYTES);
        let l = layout(width, height, stride, PixelFormat::Xbgr8888);
        let (out, width, height) = render(l, (70, 300), reader(&frame)).unwrap();
        assert_eq!((width, height, out.len()), (70, 300, 70 * 300 * 4));
        let (whole, ..) = render(l, (70, 300), |offset, buffer| {
            let offset = usize::try_from(offset).unwrap();
            buffer.copy_from_slice(&frame[offset..offset + buffer.len()]);
            Ok(())
        })
        .unwrap();
        assert_eq!(out, whole);
        // every output pixel is the mean of a 10x10 block, also where a band ends inside one
        for oy in 0..300_usize {
            for ox in 0..70_usize {
                let mut sum = 0_u32;
                for y in 0..10 {
                    for x in 0..10 {
                        sum += u32::from(frame[(oy * 10 + y) * stride + (ox * 10 + x) * 4]);
                    }
                }
                assert_eq!(
                    u32::from(out[(oy * 70 + ox) * 4]),
                    sum / 100,
                    "the pixel at {ox}, {oy}"
                );
            }
        }
    }

    #[test]
    fn a_read_that_fails_fails_the_render() {
        let result = render(layout(2, 2, 8, PixelFormat::Xrgb8888), (2, 2), |_, _| {
            Err(io::Error::other("gone"))
        });
        assert!(result.is_err());
    }

    /// A 2x3 image whose pixels are 0 to 5, row by row.
    fn numbered() -> Vec<u8> {
        (0..6_u8).flat_map(|v| [v, 0, 0, 255]).collect()
    }

    fn values(rgba: &[u8]) -> Vec<u8> {
        rgba.chunks(4).map(|pixel| pixel[0]).collect()
    }

    #[test]
    fn a_frame_turned_by_the_compositor_is_turned_back() {
        // 0 1
        // 2 3
        // 4 5
        let (out, width, height) = transformed(numbered(), 2, 3, Transform::Rotated90);
        // counter-clockwise: the right column becomes the top row
        assert_eq!((width, height), (3, 2));
        assert_eq!(values(&out), [1, 3, 5, 0, 2, 4]);
        let (out, ..) = transformed(numbered(), 2, 3, Transform::Flipped);
        assert_eq!(values(&out), [1, 0, 3, 2, 5, 4]);
        let (out, ..) = transformed(numbered(), 2, 3, Transform::Flipped180);
        assert_eq!(values(&out), [4, 5, 2, 3, 0, 1]);
        for turn in [
            Transform::Rotated90,
            Transform::Rotated180,
            Transform::Rotated270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ] {
            let (turned, width, height) = transformed(numbered(), 2, 3, turn);
            let (back, width, height) = upright(turned, width, height, turn);
            assert_eq!((width, height), (2, 3), "{turn:?}");
            assert_eq!(values(&back), values(&numbered()), "{turn:?}");
        }
    }

    #[test]
    fn a_region_is_cut_to_the_image() {
        let region = |x, y, width, height| Region {
            x,
            y,
            width,
            height,
        };
        assert_eq!(clamp(region(1, 1, 10, 10), 4, 3), Some(region(1, 1, 3, 2)));
        assert_eq!(clamp(region(9, 0, 2, 2), 4, 3), None);
        assert_eq!(clamp(region(0, 0, 0, 2), 4, 3), None);
    }

    #[test]
    fn a_png_holds_the_region_with_straight_alpha() {
        // 2x2: opaque red, half-transparent premultiplied green, then two more
        let rgba = [
            255, 0, 0, 255, 0, 64, 0, 128, //
            0, 0, 255, 255, 1, 2, 3, 255,
        ];
        let mut file = Vec::new();
        write_png(
            &mut file,
            &rgba,
            2,
            Region {
                x: 0,
                y: 0,
                width: 2,
                height: 1,
            },
        )
        .unwrap();
        let mut reader = png::Decoder::new(io::Cursor::new(file))
            .read_info()
            .unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(decoded, [255, 0, 0, 255, 0, 128, 0, 128]);

        let mut lower = Vec::new();
        write_png(
            &mut lower,
            &rgba,
            2,
            Region {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            },
        )
        .unwrap();
        let mut reader = png::Decoder::new(io::Cursor::new(lower))
            .read_info()
            .unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut decoded).unwrap();
        assert_eq!(decoded, [1, 2, 3, 255]);
    }

    fn output(name: &str) -> CaptureTarget {
        CaptureTarget::Output(OutputId(name.into()))
    }

    #[test]
    fn previews_go_round_and_none_is_taken_faster_than_the_interval() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(2)));
        let window = CaptureTarget::Toplevel(ToplevelId("w".into()));
        schedule.set_targets(&[output("A"), output("B"), window.clone()]);
        schedule.set_live(&[output("A"), output("B"), window]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        assert_eq!(schedule.next(start), Some(output("B")));
        assert_eq!(
            schedule.next(start),
            Some(CaptureTarget::Toplevel(ToplevelId("w".into())))
        );
        assert_eq!(schedule.next(start + Duration::from_secs(1)), None);
        assert_eq!(schedule.deadline(), Some(start + Duration::from_secs(2)));
        assert_eq!(
            schedule.next(start + Duration::from_secs(2)),
            Some(output("A"))
        );
    }

    #[test]
    fn a_target_that_stays_keeps_its_place_and_a_new_one_is_due_at_once() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(10)));
        schedule.set_live(&[output("A"), output("B")]);
        schedule.set_targets(&[output("A")]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        schedule.set_targets(&[output("A"), output("B")]);
        assert_eq!(schedule.next(start), Some(output("B")));
        assert_eq!(schedule.next(start), None);
        schedule.set_targets(&[]);
        assert_eq!(schedule.next(start), None);
        assert_eq!(schedule.deadline(), None);
    }

    #[test]
    fn the_interval_has_a_floor_and_a_default() {
        let mut schedule = Schedule::default();
        schedule.set_live(&[output("A")]);
        schedule.set_targets(&[output("A")]);
        let start = Instant::now();
        schedule.next(start);
        assert_eq!(schedule.deadline(), Some(start + DEFAULT_INTERVAL));
        schedule.set_interval(Some(Duration::from_millis(5)));
        assert_eq!(schedule.deadline(), Some(start + MIN_INTERVAL));
    }

    #[test]
    fn a_target_that_is_not_live_is_taken_once() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(1)));
        schedule.set_targets(&[output("A"), output("B")]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        assert_eq!(schedule.next(start), Some(output("B")));
        assert_eq!(schedule.next(start + Duration::from_secs(60)), None);
        assert_eq!(schedule.deadline(), None);
        // a target that stays is not taken again when the list changes
        schedule.set_targets(&[output("B"), output("A"), output("C")]);
        assert_eq!(schedule.next(start), Some(output("C")));
        assert_eq!(schedule.next(start + Duration::from_secs(60)), None);
    }

    #[test]
    fn a_live_target_is_taken_each_interval_and_a_target_gone_still_stops() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(1)));
        schedule.set_targets(&[output("A"), output("B")]);
        schedule.set_live(&[output("B"), output("gone")]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        assert_eq!(schedule.next(start), Some(output("B")));
        assert_eq!(schedule.next(start + Duration::from_millis(500)), None);
        assert_eq!(schedule.deadline(), Some(start + Duration::from_secs(1)));
        let later = start + Duration::from_secs(1);
        assert_eq!(schedule.next(later), Some(output("B")));
        assert_eq!(
            schedule.next(later + Duration::from_secs(5)),
            Some(output("B"))
        );
        schedule.set_live(&[]);
        assert_eq!(schedule.next(later + Duration::from_secs(60)), None);
        assert_eq!(schedule.deadline(), None);
    }

    #[test]
    fn a_target_that_turns_live_is_due_at_once_when_its_last_frame_is_old() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(10)));
        schedule.set_targets(&[output("A")]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        schedule.set_live(&[output("A")]);
        assert_eq!(schedule.next(start + Duration::from_secs(1)), None);
        assert_eq!(
            schedule.next(start + Duration::from_secs(10)),
            Some(output("A"))
        );
    }

    #[test]
    fn a_failed_target_that_is_not_live_is_tried_again_after_an_interval() {
        let mut schedule = Schedule::default();
        schedule.set_interval(Some(Duration::from_secs(2)));
        schedule.set_targets(&[output("A")]);
        let start = Instant::now();
        assert_eq!(schedule.next(start), Some(output("A")));
        schedule.failed(&output("A"));
        assert_eq!(schedule.next(start + Duration::from_secs(1)), None);
        assert_eq!(
            schedule.next(start + Duration::from_secs(2)),
            Some(output("A"))
        );
        assert_eq!(schedule.next(start + Duration::from_secs(60)), None);
    }
}
