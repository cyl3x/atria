//! Images from outside: [`Pixels`], decoded off the UI thread and carried in a state, the
//! [`Picture`] the UI thread makes from them, the [`Image`] a view shows, and [`ImageCache`],
//! which makes a picture once per key while the same pixels come. It decodes nothing and names
//! no toolkit: the runtime makes its own image from a picture.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    rc::Rc,
    sync::Arc,
};

/// Decoded pixels: 8 bits per channel, RGBA, premultiplied, `width * height * 4` bytes.
///
/// Plain data, so a worker can decode them and a state can carry them to the UI thread; the
/// picture the config sees is made from them there ([`Picture`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

impl Pixels {
    /// Pixels from their bytes; `None` when a side is 0 or `rgba` isn't `width * height * 4`
    /// bytes long.
    pub fn new(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        Self::from_shared(width, height, rgba.into())
    }

    /// Pixels from `rgba` whose alpha isn't premultiplied, as most image formats and D-Bus
    /// services have them, premultiplied in place; `None` as for [`new`](Self::new).
    pub fn from_straight_alpha(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Self> {
        let premultiply = |channel: u8, alpha: u8| {
            u8::try_from((u16::from(channel) * u16::from(alpha) + 127) / 255).unwrap_or(u8::MAX)
        };
        for [red, green, blue, alpha] in rgba.as_chunks_mut::<4>().0 {
            *red = premultiply(*red, *alpha);
            *green = premultiply(*green, *alpha);
            *blue = premultiply(*blue, *alpha);
        }
        Self::new(width, height, &rgba)
    }

    /// Pixels that share the bytes of `rgba` with their owner, which holds them premultiplied;
    /// `None` as for [`new`](Self::new).
    pub fn from_shared(width: u32, height: u32, rgba: Arc<[u8]>) -> Option<Self> {
        let expected = u64::from(width) * u64::from(height) * 4;
        (width > 0 && height > 0 && u64::try_from(rgba.len()).ok() == Some(expected)).then_some(
            Self {
                width,
                height,
                rgba,
            },
        )
    }

    /// The bytes, shared with whoever else holds them; [`Arc::get_mut`] tells when nobody does.
    #[must_use]
    pub fn into_shared(self) -> Arc<[u8]> {
        self.rgba
    }

    /// The width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The bytes.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// These pixels shrunk to at most `side` pixels on the longer side; `None` for a `side` of 0.
    ///
    /// Each new pixel is the average of the old ones it covers, premultiplied in and out, which
    /// is what makes averaging right. A copy that shares the bytes when they fit.
    ///
    /// Takes time in proportion to the pixels: run it off the services thread for a large image.
    pub fn shrunk(&self, side: u32) -> Option<Self> {
        let (width, height) = (self.width, self.height);
        let longest = width.max(height);
        if side == 0 {
            return None;
        }
        if longest <= side {
            return Some(self.clone());
        }
        let fit = |length: u32| {
            u32::try_from(u64::from(length) * u64::from(side) / u64::from(longest))
                .unwrap_or(1)
                .max(1)
        };
        let (new_width, new_height) = (fit(width), fit(height));
        let source = |index: u32, new: u32, old: u32| {
            let from = u64::from(index) * u64::from(old) / u64::from(new);
            let to = (u64::from(index + 1) * u64::from(old) / u64::from(new)).max(from + 1);
            (
                usize::try_from(from).unwrap_or(0),
                usize::try_from(to).unwrap_or(0),
            )
        };
        let columns = usize::try_from(width).ok()?;
        let mut rgba = Vec::with_capacity(
            usize::try_from(new_width)
                .ok()?
                .checked_mul(usize::try_from(new_height).ok()?)?
                .checked_mul(4)?,
        );
        for y in 0..new_height {
            let (top, bottom) = source(y, new_height, height);
            for x in 0..new_width {
                let (left, right) = source(x, new_width, width);
                let mut sum = [0_u64; 4];
                for row in top..bottom {
                    for column in left..right {
                        let at = row
                            .checked_mul(columns)?
                            .checked_add(column)?
                            .checked_mul(4)?;
                        for (channel, total) in self.rgba.get(at..at + 4)?.iter().zip(&mut sum) {
                            *total += u64::from(*channel);
                        }
                    }
                }
                let count = u64::try_from((bottom - top) * (right - left)).ok()?;
                rgba.extend(sum.map(|total| u8::try_from(total / count).unwrap_or(u8::MAX)));
            }
        }
        Self::new(new_width, new_height, &rgba)
    }
}

/// Pixels as the UI thread holds them.
///
/// The runtime makes its own image from them the first time the picture is an answer, keeps that
/// in place of the pixels, and hands out the same image from then on, so a picture answered again
/// is the image it was, not a new upload.
#[derive(Clone)]
pub struct Picture(Rc<PictureInner>);

struct PictureInner {
    width: u32,
    height: u32,
    /// Keeps the buffer's address from being reused while the picture lives, which is what
    /// [`Made`] finds pictures by.
    buffer: Arc<[u8]>,
    content: RefCell<Content>,
}

enum Content {
    Pixels,
    Made(Box<dyn Any>),
}

impl Picture {
    /// A picture of `pixels`.
    pub fn new(pixels: Pixels) -> Self {
        Self(Rc::new(PictureInner {
            width: pixels.width,
            height: pixels.height,
            buffer: pixels.rgba,
            content: RefCell::new(Content::Pixels),
        }))
    }

    /// The size in pixels, as (width, height).
    pub fn size(&self) -> (u32, u32) {
        (self.0.width, self.0.height)
    }

    /// What the picture holds decoded: 4 bytes per pixel.
    pub fn bytes(&self) -> u64 {
        u64::from(self.0.width) * u64::from(self.0.height) * 4
    }

    /// The runtime's image of the picture: `build` makes it from (width, height, pixels) the
    /// first time. `None` when the picture was made into something else of another type.
    pub fn made<T: Clone + 'static>(&self, build: impl FnOnce(u32, u32, &[u8]) -> T) -> Option<T> {
        let mut content = self.0.content.borrow_mut();
        if let Content::Pixels = &*content {
            let native = build(self.0.width, self.0.height, &self.0.buffer);
            *content = Content::Made(Box::new(native));
        }
        match &*content {
            Content::Made(native) => native.downcast_ref::<T>().cloned(),
            Content::Pixels => None,
        }
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Picture")
            .field("width", &self.0.width)
            .field("height", &self.0.height)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// An image in a view, a Slint `image`.
///
/// It is the picture the UI thread made from decoded pixels ([`ImageCache`]); the empty image, the
/// default, shows nothing. UI thread only. A config never passes an image back.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Image(pub Option<Picture>);

/// A picture as an ask's answer: decoded pixels that cross threads, which the UI thread shows as
/// an `image`.
///
/// Equal while the pixels share their data. Each conversion makes a new [`Picture`]; the runtime
/// converts an answer once and keeps the picture for as long as the answer stays, so a binding
/// that runs again doesn't upload a new texture.
#[derive(Debug, Clone, Default)]
pub struct ImageAnswer(pub Option<Pixels>);

impl PartialEq for ImageAnswer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => {
                left.width == right.width
                    && left.height == right.height
                    && Arc::ptr_eq(&left.rgba, &right.rgba)
            }
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for ImageAnswer {}

impl ImageAnswer {
    /// The picture of the pixels, the one made before while someone still holds it: whoever
    /// shows an answer keeps the picture while the answer stays. UI thread.
    pub fn picture(&self) -> Option<Picture> {
        let pixels = self.0.as_ref()?;
        Some(MADE.with(|made| made.borrow_mut().picture(pixels)))
    }
}

thread_local! {
    static MADE: RefCell<Made> = RefCell::new(Made::default());
}

/// The pictures made from answers, once per pixel buffer: a buffer is found by its address, and
/// its picture lives as long as whoever shows it holds it, so the pixels go with the last
/// answer's value. A dead entry costs a few bytes until the map has doubled since the last prune.
#[derive(Default)]
struct Made {
    by_buffer: BTreeMap<usize, std::rc::Weak<PictureInner>>,
    pruned_at: usize,
}

/// The map's size below which it is never pruned.
const MADE_PRUNE_FLOOR: usize = 16;

impl Made {
    fn picture(&mut self, pixels: &Pixels) -> Picture {
        let address = Arc::as_ptr(&pixels.rgba).cast::<u8>() as usize;
        if let Some(picture) = self
            .by_buffer
            .get(&address)
            .and_then(std::rc::Weak::upgrade)
            && Arc::ptr_eq(&picture.buffer, &pixels.rgba)
            && (picture.width, picture.height) == (pixels.width, pixels.height)
        {
            return Picture(picture);
        }
        if self.by_buffer.len() >= self.pruned_at.saturating_mul(2).max(MADE_PRUNE_FLOOR) {
            self.by_buffer
                .retain(|_, picture| picture.strong_count() > 0);
            self.pruned_at = self.by_buffer.len();
        }
        let picture = Picture::new(pixels.clone());
        self.by_buffer.insert(address, Rc::downgrade(&picture.0));
        picture
    }
}

/// What a surface keeps for reuse, for `atria msg stats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheStats {
    /// What it caches, such as `icons`.
    pub name: &'static str,
    /// How many entries it holds.
    pub entries: u64,
    /// What they hold in memory, where that is known.
    pub bytes: Option<u64>,
}

/// What a global keeps for reuse and tells `atria msg stats` about. UI thread only.
pub trait Cached {
    /// What it holds now.
    fn stats(&self) -> CacheStats;

    /// Called after each pass of the global's view, with everything the pass asked for done.
    fn end_of_pass(&self) {}
}

/// The pictures a view made from pixels, by key (a row's id): a picture is made once for as long
/// as the same pixels come, so a state that changes something else doesn't copy the image again.
///
/// It prunes itself: after each pass of the view ([`Cached::end_of_pass`]) the pictures the pass
/// didn't ask for are dropped, so a picture goes when its row does.
/// UI thread only; its borrows are short and never held across a call into Slint.
#[derive(Debug)]
pub struct ImageCache<K: Ord> {
    name: &'static str,
    pictures: RefCell<BTreeMap<K, Entry>>,
    pass: Cell<u64>,
}

#[derive(Debug)]
struct Entry {
    pixels: Pixels,
    picture: Picture,
    /// The pass that last asked for the picture.
    asked: u64,
}

impl<K: Ord> ImageCache<K> {
    /// An empty cache that `msg stats` lists as `name`.
    #[must_use]
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            pictures: RefCell::new(BTreeMap::new()),
            pass: Cell::new(0),
        }
    }

    /// The picture of `pixels` for `key`: the one made before while `pixels` share their data
    /// with the ones it was made from, otherwise a new one.
    ///
    /// The key stays in the cache until a pass of the view doesn't ask for it.
    pub fn picture(&self, key: K, pixels: &Pixels) -> Picture {
        let pass = self.pass.get();
        let mut pictures = self.pictures.borrow_mut();
        if let Some(entry) = pictures.get_mut(&key)
            && std::ptr::eq(entry.pixels.rgba(), pixels.rgba())
        {
            entry.asked = pass;
            return entry.picture.clone();
        }
        let picture = Picture::new(pixels.clone());
        pictures.insert(
            key,
            Entry {
                pixels: pixels.clone(),
                picture: picture.clone(),
                asked: pass,
            },
        );
        picture
    }
}

impl<K: Ord> Cached for ImageCache<K> {
    /// What the cache holds: how many pictures, and the memory they take decoded.
    fn stats(&self) -> CacheStats {
        let pictures = self.pictures.borrow();
        CacheStats {
            name: self.name,
            entries: u64::try_from(pictures.len()).unwrap_or(u64::MAX),
            bytes: Some(pictures.values().map(|entry| entry.picture.bytes()).sum()),
        }
    }

    fn end_of_pass(&self) {
        let pass = self.pass.get();
        self.pictures
            .borrow_mut()
            .retain(|_, entry| entry.asked == pass);
        self.pass.set(pass.wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(shade: u8) -> Pixels {
        Pixels::new(1, 1, &[shade; 4]).unwrap()
    }

    #[test]
    fn answers_with_the_same_buffer_make_equal_pictures() {
        let first = pixels(7);
        let again = ImageAnswer(Some(first.clone()));
        let answer = ImageAnswer(Some(first));
        let picture = answer.picture();
        assert_eq!(picture, again.picture());
        assert_ne!(picture, ImageAnswer(Some(pixels(7))).picture());
    }

    #[test]
    fn a_picture_goes_with_the_last_that_holds_it() {
        let pixels = pixels(9);
        let buffer = Arc::downgrade(&pixels.rgba);
        let answer = ImageAnswer(Some(pixels));
        let picture = answer.picture();
        drop(answer);
        assert_eq!(buffer.strong_count(), 1, "the picture holds the pixels");
        drop(picture);
        assert_eq!(buffer.strong_count(), 0, "nothing keeps them once it goes");
    }

    #[test]
    fn a_buffer_is_freed_once_its_picture_goes() {
        let pixels = pixels(9);
        let buffer = Arc::downgrade(&pixels.rgba);
        let picture = ImageAnswer(Some(pixels)).picture();
        picture.as_ref().unwrap().made(|_, _, _| 0_u8);
        drop(picture);
        assert_eq!(buffer.strong_count(), 0);
        // the map holds no Weak to the buffer, which would keep its allocation
        assert_eq!(buffer.weak_count(), 0);
    }

    #[test]
    fn the_made_map_stays_bounded() {
        let mut made = Made::default();
        for shade in 0..1000_u32 {
            let pixels = Pixels::new(1, 1, &shade.to_le_bytes()).unwrap();
            made.picture(&pixels);
        }
        assert!(
            made.by_buffer.len() <= MADE_PRUNE_FLOOR,
            "{}",
            made.by_buffer.len()
        );
    }

    #[test]
    fn a_reused_address_makes_a_new_picture() {
        let mut made = Made::default();
        let first = pixels(1);
        let address = Arc::as_ptr(&first.rgba).cast::<u8>() as usize;
        // a live picture of another buffer under this address, as a reused address leaves it
        let stale = Picture::new(pixels(1));
        made.by_buffer.insert(address, Rc::downgrade(&stale.0));
        assert_ne!(made.picture(&first), stale);
    }

    #[test]
    fn pixels_shrink_to_the_longer_side_and_are_averaged() {
        let wide = Pixels::new(8, 2, &[200; 8 * 2 * 4]).unwrap();
        let shrunk = wide.shrunk(4).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (4, 1));
        assert!(shrunk.rgba().iter().all(|byte| *byte == 200));
        assert_eq!(wide.shrunk(8).unwrap(), wide);
        assert_eq!(wide.shrunk(0), None);
    }

    #[test]
    fn straight_alpha_is_premultiplied() {
        let pixels = Pixels::from_straight_alpha(2, 1, vec![255, 0, 0, 128, 10, 20, 30, 255]);
        assert_eq!(
            pixels.as_ref().map(Pixels::rgba),
            Some(&[128, 0, 0, 128, 10, 20, 30, 255][..])
        );
        assert_eq!(Pixels::from_straight_alpha(1, 1, vec![0; 3]), None);
        assert_eq!(Pixels::new(0, 1, &[]), None);
        assert_eq!(Pixels::new(3, 0, &[]), None);
    }

    #[test]
    fn an_answer_is_equal_while_its_pixels_are_the_same_allocation() {
        let answer = ImageAnswer(Some(pixels(5)));
        assert_eq!(answer, answer.clone());
        assert_ne!(answer, ImageAnswer(Some(pixels(5))), "other data");
        assert_eq!(answer.picture().unwrap().size(), (1, 1));
        assert_eq!(ImageAnswer::default().picture(), None);
    }

    #[test]
    fn a_picture_is_made_into_the_runtimes_image_once() {
        let picture = Picture::new(pixels(7));
        let mut made = 0;
        let mut native = |width, height, rgba: &[u8]| {
            made += 1;
            (width, height, rgba.to_vec())
        };
        assert_eq!(picture.made(&mut native), Some((1, 1, vec![7; 4])));
        assert_eq!(picture.clone().made(&mut native), Some((1, 1, vec![7; 4])));
        assert_eq!(made, 1);
        assert_eq!(picture.made(|_, _, _| 0_u8), None, "made into another type");
        assert_eq!(picture.size(), (1, 1));
        assert_eq!(picture.bytes(), 4);
    }

    #[test]
    fn a_picture_is_made_once_while_the_same_pixels_come() {
        let cache = ImageCache::new("test");
        let first = pixels(1);
        let made = cache.picture(7, &first);
        assert_eq!(cache.picture(7, &first.clone()), made);
        // equal bytes in another allocation are another picture
        assert_ne!(cache.picture(7, &pixels(1)), made);
        assert_eq!(cache.stats().entries, 1);
        assert_ne!(cache.picture(8, &first), made);
        assert_eq!(
            cache.stats(),
            CacheStats {
                name: "test",
                entries: 2,
                bytes: Some(8),
            }
        );
    }

    #[test]
    fn a_pass_drops_the_pictures_it_did_not_ask_for() {
        let cache = ImageCache::new("test");
        let (one, two) = (pixels(1), pixels(2));
        let made = cache.picture(1, &one);
        cache.picture(2, &two);
        cache.end_of_pass();
        assert_eq!(cache.stats().entries, 2, "both were asked for in the pass");

        assert_eq!(
            cache.picture(1, &one),
            made,
            "asked again: the same picture"
        );
        cache.end_of_pass();
        assert_eq!(cache.stats().entries, 1, "2 wasn't asked for");

        cache.end_of_pass();
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().bytes, Some(0));
    }

    #[test]
    fn shrinking_averages_the_pixels_each_new_one_covers() {
        let row =
            |shades: &[u8]| -> Vec<u8> { shades.iter().flat_map(|shade| [*shade; 4]).collect() };
        let wide = Pixels::new(
            4,
            2,
            &[row(&[0, 40, 100, 200]), row(&[0, 40, 100, 200])].concat(),
        )
        .unwrap();
        let shrunk = wide.shrunk(2).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (2, 1));
        assert_eq!(shrunk.rgba(), row(&[20, 150]));

        let uneven = Pixels::new(6, 1, &row(&[0, 30, 60, 90, 120, 150])).unwrap();
        assert_eq!(uneven.shrunk(2).unwrap().rgba(), row(&[30, 120]));

        let tall = Pixels::new(
            2,
            4,
            &[
                row(&[0, 0]),
                row(&[40, 40]),
                row(&[100, 100]),
                row(&[200, 200]),
            ]
            .concat(),
        )
        .unwrap();
        assert_eq!((tall.width(), tall.height()), (2, 4));
        let shrunk = tall.shrunk(2).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (1, 2));
        assert_eq!(shrunk.rgba(), row(&[20, 150]));
    }

    #[test]
    fn a_picture_reports_its_own_size_and_a_debug_form() {
        let picture = Picture::new(Pixels::new(2, 3, &[0; 24]).unwrap());
        assert_eq!(picture.size(), (2, 3));
        assert_eq!(picture.bytes(), 24);
        let shown = format!("{picture:?}");
        assert!(
            shown.contains("width: 2") && shown.contains("height: 3"),
            "{shown}"
        );
        assert_eq!(ImageAnswer::default(), ImageAnswer::default());
        assert_ne!(ImageAnswer::default(), ImageAnswer(Some(pixels(1))));
    }
}
