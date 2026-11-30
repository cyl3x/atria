//! Reading what `Notify` receives: the hints, the actions, the timeout, and icons. Pure, so it's
//! tested without a bus.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use atria_core::{MAX_ACTIONS, MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded, bounded_line};
use atria_dbus::{Sandbox, VARIANT, VARIANT_FIELDS, lenient};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use zbus::{Signature, Type};

use crate::state::{Action, Icon, Image, InlineReply, NotificationId, Pixels, Urgency};

/// The action key that marks the inline reply (KDE's extension), rather than an action.
const INLINE_REPLY: &str = "inline-reply";

/// The most bytes of `image-data` that are kept; a larger image is refused, not shrunk (a
/// 1024 by 1024 RGBA image is 4 MiB).
const MAX_IMAGE_BYTES: usize = 8 << 20;

/// The longest action key kept; an action with a longer one is dropped, since a key is returned
/// to the application as it was sent.
const MAX_KEY_BYTES: usize = 4096;

/// The longest side an image is kept at: a notification shows its picture at about 40 pt, so
/// 256 pixels cover a scale of 3 with room. Larger images are shrunk on arrival.
pub(crate) const MAX_IMAGE_SIDE: u32 = 256;

/// The `app_name` of the shell's own notifications.
const OWN_APP: &str = "atria";

/// Who sent a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The shell itself (`Notifications.notify`).
    Shell,
    /// An application, over the bus.
    App,
    /// An application in a sandbox, or one that couldn't be shown not to be in one.
    SandboxedApp,
}

/// A notification as `Notify` delivers it, read into plain data.
#[derive(Debug)]
pub(crate) struct Incoming {
    /// The notification to replace (`replaces_id`), if it's not 0.
    pub(crate) replaces: Option<NotificationId>,
    /// The unique bus name of the caller: the one the notification's signals go to, and the only
    /// one that may replace or close it. `None` for the shell's own, and until the server sets it.
    pub(crate) sender: Option<String>,
    /// Who sent it, as far as is known; [`Origin::SandboxedApp`] is only found out for a call that
    /// [`needs_sandbox_check`](Self::needs_sandbox_check), which is what it changes
    /// ([`restrict_for_sandbox`](Self::restrict_for_sandbox)).
    pub(crate) origin: Origin,
    pub(crate) app_name: String,
    pub(crate) app_icon: Option<Icon>,
    pub(crate) summary: String,
    pub(crate) body: String,
    pub(crate) actions: Vec<Action>,
    pub(crate) reply: Option<InlineReply>,
    pub(crate) urgency: Urgency,
    pub(crate) image: Option<Image>,
    pub(crate) desktop_entry: Option<String>,
    pub(crate) resident: bool,
    pub(crate) transient: bool,
    /// The tag of the `synchronous` hints: a notification with the same tag and `app_name` replaces
    /// the newest open one that has it.
    pub(crate) tag: Option<String>,
    pub(crate) expiry: Expiry,
    /// The `value` hint, clamped to 0 to 100.
    pub(crate) progress: Option<i32>,
    /// The `category` hint as sent; empty without one.
    pub(crate) category: String,
}

impl Incoming {
    /// A notification of the shell's own: no actions, no reply, the default timeout.
    pub(crate) fn own(summary: String, body: String, icon_text: &str, urgency: Urgency) -> Self {
        Self {
            replaces: None,
            sender: None,
            origin: Origin::Shell,
            app_name: OWN_APP.to_owned(),
            app_icon: icon(icon_text),
            summary,
            body,
            actions: Vec::new(),
            reply: None,
            urgency,
            image: None,
            desktop_entry: None,
            resident: false,
            transient: false,
            tag: None,
            expiry: Expiry::Default,
            progress: None,
            category: String::new(),
        }
    }
}

impl Incoming {
    /// Whether it matters if the caller is sandboxed: it names a file or a desktop entry, replaces a
    /// notification, or carries a synchronous tag, which replaces one.
    pub(crate) fn needs_sandbox_check(&self) -> bool {
        self.replaces.is_some()
            || self.tag.is_some()
            || self.desktop_entry.is_some()
            || matches!(self.app_icon, Some(Icon::Path(_)))
            || matches!(self.image, Some(Image::Icon(Icon::Path(_))))
    }

    /// Applies what is known of the caller. A sandboxed one may not name a file: the shell isn't
    /// sandboxed and would show a file the sandbox can't read, to an app that may record the
    /// screen. Icon names and pixels stay. It is the application its sandbox belongs to, whatever
    /// its `desktop-entry` hint says, and its `replaces_id` is honoured only from its own
    /// connection (the store looks at [`origin`](Self::origin)).
    pub(crate) fn restrict_for_sandbox(&mut self, sandbox: Option<Sandbox>) {
        let Some(sandbox) = sandbox else {
            self.origin = Origin::App;
            return;
        };
        self.origin = Origin::SandboxedApp;
        self.desktop_entry = sandbox.app_id;
        if matches!(self.app_icon, Some(Icon::Path(_))) {
            self.app_icon = None;
        }
        if matches!(self.image, Some(Image::Icon(Icon::Path(_)))) {
            self.image = None;
        }
    }
}

/// When a notification expires, from `Notify`'s `expire_timeout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expiry {
    /// After the server's default (-1, or any other negative value).
    Default,
    /// Never (0).
    Never,
    /// After this long (a positive number of milliseconds).
    After(Duration),
}

impl Expiry {
    pub(crate) fn from_timeout(expire_timeout: i32) -> Self {
        match u64::try_from(expire_timeout) {
            Ok(0) => Self::Never,
            Ok(milliseconds) => Self::After(Duration::from_millis(milliseconds)),
            Err(_negative) => Self::Default,
        }
    }
}

/// The hints the server reads from `Notify`'s `a{sv}`; it ignores the others.
///
/// A hint of the wrong type is skipped as if it were missing, rather than failing the
/// notification. Image data is read into bytes directly: as generic variants, every byte would
/// take a variant's size.
#[derive(Debug, Default, Deserialize, Type)]
#[zbus(signature = "a{sv}")]
#[serde(default)]
pub(crate) struct Hints {
    #[serde(deserialize_with = "urgency")]
    urgency: Option<Urgency>,
    #[serde(deserialize_with = "lenient")]
    resident: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    transient: Option<bool>,
    #[serde(rename = "desktop-entry", deserialize_with = "lenient")]
    desktop_entry: Option<String>,
    #[serde(rename = "image-data", deserialize_with = "lenient")]
    image_data: Option<RawImage>,
    /// `image-data`'s name in specification 1.1.
    #[serde(rename = "image_data", deserialize_with = "lenient")]
    image_data_1_1: Option<RawImage>,
    /// The image's name in specification 1.0, lowest in precedence.
    #[serde(rename = "icon_data", deserialize_with = "lenient")]
    icon_data: Option<RawImage>,
    #[serde(rename = "image-path", deserialize_with = "lenient")]
    image_path: Option<String>,
    #[serde(rename = "x-kde-reply-placeholder-text", deserialize_with = "lenient")]
    reply_placeholder: Option<String>,
    #[serde(
        rename = "x-canonical-private-synchronous",
        deserialize_with = "lenient"
    )]
    canonical_synchronous: Option<String>,
    #[serde(rename = "private-synchronous", deserialize_with = "lenient")]
    private_synchronous: Option<String>,
    #[serde(deserialize_with = "lenient")]
    synchronous: Option<String>,
    #[serde(deserialize_with = "lenient")]
    value: Option<i32>,
    #[serde(deserialize_with = "lenient")]
    category: Option<String>,
}

/// `Notify`'s arguments besides the hints.
#[derive(Debug)]
pub(crate) struct Arguments {
    pub(crate) app_name: String,
    pub(crate) replaces_id: u32,
    pub(crate) app_icon: String,
    pub(crate) summary: String,
    pub(crate) body: String,
    /// Keys and labels, alternating.
    pub(crate) actions: Vec<String>,
    pub(crate) expire_timeout: i32,
}

impl Hints {
    /// Reads a notification from `Notify`'s other arguments and these hints.
    pub(crate) fn incoming(self, arguments: Arguments) -> Incoming {
        let image = self.image();
        let tag = self.tag();
        let (actions, reply) = split_actions(
            arguments.actions,
            self.reply_placeholder.as_deref().unwrap_or_default(),
        );
        Incoming {
            replaces: (arguments.replaces_id != 0).then_some(NotificationId(arguments.replaces_id)),
            sender: None,
            origin: Origin::App,
            app_name: bounded_line(arguments.app_name, MAX_NAME_CHARS),
            app_icon: icon(&arguments.app_icon),
            summary: bounded_line(arguments.summary, MAX_NAME_CHARS),
            body: bounded(arguments.body, MAX_TEXT_CHARS),
            actions,
            reply,
            urgency: self.urgency.unwrap_or_default(),
            image,
            desktop_entry: self
                .desktop_entry
                .map(|entry| bounded_line(entry, MAX_NAME_CHARS))
                .filter(|entry| !entry.is_empty()),
            resident: self.resident.unwrap_or(false),
            transient: self.transient.unwrap_or(false),
            tag,
            expiry: Expiry::from_timeout(arguments.expire_timeout),
            progress: self.value.map(|value| value.clamp(0, 100)),
            category: bounded_line(self.category.unwrap_or_default(), MAX_NAME_CHARS),
        }
    }

    /// The tag of the first non-empty synchronous hint, `x-canonical-private-synchronous` first.
    fn tag(&self) -> Option<String> {
        [
            &self.canonical_synchronous,
            &self.private_synchronous,
            &self.synchronous,
        ]
        .into_iter()
        .flatten()
        .map(|tag| bounded_line(tag.clone(), MAX_NAME_CHARS))
        .find(|tag| !tag.is_empty())
    }

    /// Whether a hint carries raw pixels, which take work to convert.
    pub(crate) fn has_pixels(&self) -> bool {
        self.image_data.is_some() || self.image_data_1_1.is_some() || self.icon_data.is_some()
    }

    /// The first image present and valid, in the specification's order of precedence (with
    /// `app_icon`, kept apart, between `image-path` and `icon_data`).
    fn image(&self) -> Option<Image> {
        let pixels = |raw: &Option<RawImage>| {
            raw.as_ref()
                .and_then(RawImage::normalize)
                .and_then(|pixels| pixels.shrunk(MAX_IMAGE_SIDE))
                .map(Image::Pixels)
        };
        pixels(&self.image_data)
            .or_else(|| pixels(&self.image_data_1_1))
            .or_else(|| self.image_path.as_deref().and_then(icon).map(Image::Icon))
            .or_else(|| pixels(&self.icon_data))
    }
}

/// Image data as the specification sends it, `(iiibiiay)`.
#[derive(Debug, Deserialize, Type)]
struct RawImage {
    width: i32,
    height: i32,
    rowstride: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    channels: i32,
    /// Empty when the bytes are over [`MAX_IMAGE_BYTES`].
    #[serde(deserialize_with = "capped_bytes")]
    data: Vec<u8>,
}

/// Reads an `ay` as one slice, copied only when it is within the cap: element by element, a
/// 4 MiB picture would cost the services thread tens of milliseconds, and a refused one too.
fn capped_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    deserializer.deserialize_bytes(CappedBytes)
}

struct CappedBytes;

impl Visitor<'_> for CappedBytes {
    type Value = Vec<u8>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of bytes")
    }

    fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
        Ok(if bytes.len() <= MAX_IMAGE_BYTES {
            bytes.to_vec()
        } else {
            Vec::new()
        })
    }
}

impl RawImage {
    /// The image as tightly packed RGBA, 8 bits per channel, its alpha premultiplied, which is how
    /// the UI makes its picture from it: done here, once, on the services runtime, where the UI
    /// would do it on its own thread.
    ///
    /// Each row starts `rowstride` bytes after the one before; rows may be padded, and `GdkPixbuf`
    /// doesn't pad the last one. `None` for an image the fields don't describe consistently:
    /// a side of 0 or less, other than 8 bits per sample, other than 3 channels without alpha or
    /// 4 channels, a rowstride shorter than a row, or too little data.
    fn normalize(&self) -> Option<Pixels> {
        let width = u32::try_from(self.width).ok().filter(|&width| width > 0)?;
        let height = u32::try_from(self.height)
            .ok()
            .filter(|&height| height > 0)?;
        if self.bits_per_sample != 8 {
            return None;
        }
        let channels: usize = match (self.channels, self.has_alpha) {
            (4, _) => 4,
            (3, false) => 3,
            _ => return None,
        };
        let columns = usize::try_from(width).ok()?;
        let row = columns.checked_mul(channels)?;
        let stride = usize::try_from(self.rowstride)
            .ok()
            .filter(|&stride| stride >= row)?;
        let rows = usize::try_from(height).ok()?;
        let needed = stride.checked_mul(rows.checked_sub(1)?)?.checked_add(row)?;
        if self.data.len() < needed {
            return None;
        }
        // checked against the data first, so a size the data doesn't back allocates nothing
        let mut rgba = Vec::with_capacity(columns.checked_mul(rows)?.checked_mul(4)?);
        for start in (0..rows).map(|y| y * stride) {
            for pixel in self.data.get(start..start + row)?.chunks_exact(channels) {
                match *pixel {
                    [red, green, blue] => rgba.extend_from_slice(&[red, green, blue, u8::MAX]),
                    [red, green, blue, alpha] => {
                        let alpha = if self.has_alpha { alpha } else { u8::MAX };
                        rgba.extend_from_slice(&[red, green, blue, alpha]);
                    }
                    _ => return None,
                }
            }
        }
        Pixels::from_straight_alpha(width, height, rgba)
    }
}

/// Reads `app_icon` or `image-path`: a `file://` URI or an absolute path is a file, anything
/// else an icon name. `None` for an empty string, or a URI that isn't a local absolute path in
/// UTF-8.
pub(crate) fn icon(text: &str) -> Option<Icon> {
    if text.is_empty() {
        None
    } else if let Some(path) = text.strip_prefix("file://") {
        let path = percent_decode_str(path).decode_utf8().ok()?;
        path.starts_with('/')
            .then(|| Icon::Path(PathBuf::from(path.as_ref())))
    } else if text.starts_with('/') {
        Some(Icon::Path(PathBuf::from(text)))
    } else {
        Some(Icon::Name(text.to_owned()))
    }
}

/// Splits `Notify`'s flat list of keys and labels into the actions and the inline reply, the
/// action keyed `inline-reply`. A key without a label at the end is dropped. A key goes back to
/// the application as it was sent, so one that is too long, or has a NUL, drops its action.
fn split_actions(flat: Vec<String>, placeholder: &str) -> (Vec<Action>, Option<InlineReply>) {
    let mut actions = Vec::new();
    let mut reply = None;
    // one pair more than may be kept: the inline reply is not an action
    let mut items = flat.into_iter().take(2 * (MAX_ACTIONS + 1));
    while let (Some(key), Some(label)) = (items.next(), items.next()) {
        let label = bounded_line(label, MAX_NAME_CHARS);
        if key == INLINE_REPLY {
            reply = Some(InlineReply {
                label,
                placeholder: bounded_line(placeholder, MAX_NAME_CHARS),
            });
        } else if actions.len() < MAX_ACTIONS && key.len() <= MAX_KEY_BYTES && !key.contains('\0') {
            actions.push(Action { key, label });
        }
    }
    (actions, reply)
}

/// Reads the `urgency` hint: a byte by the specification, though some applications send another
/// integer type. An unknown level counts as missing.
fn urgency<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Urgency>, D::Error> {
    deserializer.deserialize_struct(VARIANT, VARIANT_FIELDS, UrgencyVisitor)
}

struct UrgencyVisitor;

impl<'de> Visitor<'de> for UrgencyVisitor {
    type Value = Option<Urgency>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a variant holding an integer")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let signature: Signature = seq
            .next_element()?
            .ok_or_else(|| de::Error::invalid_length(0, &self))?;
        let level = if signature == *u8::SIGNATURE {
            seq.next_element::<u8>()?.map(i64::from)
        } else if signature == *i32::SIGNATURE {
            seq.next_element::<i32>()?.map(i64::from)
        } else if signature == *u32::SIGNATURE {
            seq.next_element::<u32>()?.map(i64::from)
        } else {
            seq.next_element::<IgnoredAny>()?;
            None
        };
        Ok(level.and_then(|level| match level {
            0 => Some(Urgency::Low),
            1 => Some(Urgency::Normal),
            2 => Some(Urgency::Critical),
            _ => None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use proptest::prelude::*;
    use zbus::Variant;
    use zbus::wire::serialized::Context;
    use zbus::wire::{LE, to_bytes};

    use super::*;

    /// `hints` through the D-Bus wire format, as the server receives them.
    fn hints(hints: &HashMap<&str, Variant<'_>>) -> Hints {
        to_bytes(Context::new(LE, 0), hints)
            .unwrap()
            .deserialize::<Hints>()
            .unwrap()
            .0
    }

    fn incoming(hints: Hints, actions: &[&str], expire_timeout: i32) -> Incoming {
        hints.incoming(Arguments {
            app_name: "app".into(),
            replaces_id: 0,
            app_icon: String::new(),
            summary: "summary".into(),
            body: "body".into(),
            actions: actions.iter().map(|&item| item.to_owned()).collect(),
            expire_timeout,
        })
    }

    fn image(
        (width, height, rowstride): (i32, i32, i32),
        has_alpha: bool,
        channels: i32,
        data: Vec<u8>,
    ) -> Variant<'static> {
        Variant::from((width, height, rowstride, has_alpha, 8_i32, channels, data))
    }

    #[test]
    fn hints_are_read_by_name() {
        let read = incoming(
            hints(&HashMap::from([
                ("urgency", Variant::from(2_u8)),
                ("resident", Variant::from(true)),
                ("transient", Variant::from(true)),
                ("desktop-entry", Variant::from("org.example.App")),
                (
                    "image-path",
                    Variant::from("file:///tmp/My%20Pictures/a.png"),
                ),
                ("x-kde-reply-placeholder-text", Variant::from("Reply…")),
                ("category", Variant::from("im.received")),
            ])),
            &[],
            -1,
        );
        assert_eq!(read.urgency, Urgency::Critical);
        assert!(read.resident && read.transient);
        assert_eq!(read.desktop_entry.as_deref(), Some("org.example.App"));
        assert_eq!(
            read.image,
            Some(Image::Icon(Icon::Path("/tmp/My Pictures/a.png".into())))
        );
    }

    #[test]
    fn value_and_category_are_read_and_a_wrong_type_is_ignored() {
        let read = |hints_: &[(&str, Variant<'static>)]| {
            let read = incoming(hints(&hints_.iter().cloned().collect()), &[], -1);
            (read.progress, read.category)
        };
        assert_eq!(
            read(&[
                ("value", Variant::from(40_i32)),
                ("category", Variant::from("im.received")),
            ]),
            (Some(40), "im.received".to_owned())
        );
        assert_eq!(read(&[]), (None, String::new()));
        assert_eq!(read(&[("value", Variant::from(-5_i32))]).0, Some(0));
        assert_eq!(read(&[("value", Variant::from(i32::MAX))]).0, Some(100));
        let wrong = read(&[
            ("value", Variant::from("40")),
            ("category", Variant::from(3_u32)),
        ]);
        assert_eq!(wrong, (None, String::new()));
    }

    #[test]
    fn the_synchronous_hints_make_the_tag_the_canonical_one_first() {
        let tag = |name: &str| {
            incoming(
                hints(&HashMap::from([(name, Variant::from("volume"))])),
                &[],
                -1,
            )
            .tag
        };
        for name in [
            "x-canonical-private-synchronous",
            "private-synchronous",
            "synchronous",
        ] {
            assert_eq!(tag(name).as_deref(), Some("volume"), "{name}");
        }
        assert_eq!(tag("category"), None);
        let both = incoming(
            hints(&HashMap::from([
                ("synchronous", Variant::from("second")),
                ("x-canonical-private-synchronous", Variant::from("first")),
            ])),
            &[],
            -1,
        );
        assert_eq!(both.tag.as_deref(), Some("first"));
        let empty = incoming(
            hints(&HashMap::from([("synchronous", Variant::from(""))])),
            &[],
            -1,
        );
        assert_eq!(empty.tag, None);
    }

    #[test]
    fn hints_of_the_wrong_type_count_as_missing() {
        let read = incoming(
            hints(&HashMap::from([
                ("urgency", Variant::from("critical")),
                ("resident", Variant::from(1_u8)),
                ("image-data", Variant::from("not an image")),
                ("image-path", Variant::from(7_u32)),
            ])),
            &[],
            -1,
        );
        assert_eq!(read.urgency, Urgency::Normal);
        assert!(!read.resident);
        assert_eq!(read.image, None);
    }

    #[test]
    fn urgency_takes_other_integer_types_and_ignores_unknown_levels() {
        let level = |value: Variant<'static>| {
            incoming(hints(&HashMap::from([("urgency", value)])), &[], -1).urgency
        };
        assert_eq!(level(Variant::from(0_u8)), Urgency::Low);
        assert_eq!(level(Variant::from(2_i32)), Urgency::Critical);
        assert_eq!(level(Variant::from(0_u32)), Urgency::Low);
        assert_eq!(level(Variant::from(7_u8)), Urgency::Normal);
    }

    #[test]
    fn the_inline_reply_action_becomes_the_reply() {
        let read = incoming(
            hints(&HashMap::from([(
                "x-kde-reply-placeholder-text",
                Variant::from("Write a reply"),
            )])),
            &[
                "default",
                "Open",
                "inline-reply",
                "Send",
                "mute",
                "Mute",
                "dangling",
            ],
            -1,
        );
        assert_eq!(
            read.actions,
            [
                Action {
                    key: "default".into(),
                    label: "Open".into()
                },
                Action {
                    key: "mute".into(),
                    label: "Mute".into()
                }
            ]
        );
        assert_eq!(
            read.reply,
            Some(InlineReply {
                label: "Send".into(),
                placeholder: "Write a reply".into()
            })
        );
    }

    #[test]
    fn the_timeout_is_default_never_or_milliseconds() {
        assert_eq!(Expiry::from_timeout(-1), Expiry::Default);
        assert_eq!(Expiry::from_timeout(-7), Expiry::Default);
        assert_eq!(Expiry::from_timeout(0), Expiry::Never);
        assert_eq!(
            Expiry::from_timeout(1500),
            Expiry::After(Duration::from_millis(1500))
        );
    }

    #[test]
    fn icons_are_files_or_names() {
        assert_eq!(icon(""), None);
        assert_eq!(icon("firefox"), Some(Icon::Name("firefox".into())));
        assert_eq!(icon("/a/b.png"), Some(Icon::Path("/a/b.png".into())));
        assert_eq!(
            icon("file:///a/b%20c.png"),
            Some(Icon::Path("/a/b c.png".into()))
        );
        assert_eq!(icon("file://host/a.png"), None);
        assert_eq!(icon("file:///a/%FF.png"), None);
    }

    #[test]
    fn rgb_rows_padded_to_the_rowstride_are_packed_into_rgba() {
        // 2×2 RGB, rows of 6 bytes padded to 8, the last row unpadded as GdkPixbuf sends it
        let data = vec![
            1, 2, 3, 4, 5, 6, 0xEE, 0xEE, //
            7, 8, 9, 10, 11, 12,
        ];
        let read = incoming(
            hints(&HashMap::from([(
                "image-data",
                image((2, 2, 8), false, 3, data),
            )])),
            &[],
            -1,
        );
        let Some(Image::Pixels(pixels)) = read.image else {
            panic!("no pixels: {:?}", read.image);
        };
        assert_eq!((pixels.width(), pixels.height()), (2, 2));
        assert_eq!(
            pixels.rgba(),
            [
                1, 2, 3, 255, 4, 5, 6, 255, //
                7, 8, 9, 255, 10, 11, 12, 255
            ]
        );
    }

    #[test]
    fn rgba_rows_lose_their_padding() {
        // 1×3 RGBA with 4 bytes of padding per row, also after the last one
        let data = vec![
            1, 2, 3, 255, 0, 0, 0, 0, //
            5, 6, 7, 255, 0, 0, 0, 0, //
            9, 10, 11, 255, 0, 0, 0, 0,
        ];
        let raw = RawImage {
            width: 1,
            height: 3,
            rowstride: 8,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data,
        };
        assert_eq!(
            raw.normalize().unwrap().rgba(),
            [1, 2, 3, 255, 5, 6, 7, 255, 9, 10, 11, 255]
        );
    }

    #[test]
    fn four_channels_without_alpha_are_opaque() {
        let raw = RawImage {
            width: 1,
            height: 1,
            rowstride: 4,
            has_alpha: false,
            bits_per_sample: 8,
            channels: 4,
            data: vec![1, 2, 3, 0],
        };
        assert_eq!(raw.normalize().unwrap().rgba(), [1, 2, 3, 255]);
    }

    #[test]
    fn inconsistent_images_are_dropped() {
        let raw = |width, height, rowstride, has_alpha, bits_per_sample, channels, len| RawImage {
            width,
            height,
            rowstride,
            has_alpha,
            bits_per_sample,
            channels,
            data: vec![0; len],
        };
        // the last row is one byte short
        assert!(raw(2, 2, 8, false, 3, 3, 13).normalize().is_none());
        // a rowstride shorter than a row
        assert!(raw(2, 2, 5, false, 3, 3, 12).normalize().is_none());
        assert!(raw(0, 2, 6, false, 8, 3, 12).normalize().is_none());
        assert!(raw(2, -1, 6, false, 8, 3, 12).normalize().is_none());
        assert!(raw(2, 2, 12, true, 16, 3, 24).normalize().is_none());
        assert!(raw(2, 2, 6, true, 8, 3, 12).normalize().is_none());
        assert!(
            raw(i32::MAX, i32::MAX, i32::MAX, true, 8, 4, 16)
                .normalize()
                .is_none()
        );
        assert!(raw(2, 2, 6, false, 8, 3, 12).normalize().is_some());
    }

    /// A number that is mostly small and sometimes anything, so both the sizes that fit data and
    /// the ones that overflow come up.
    fn number() -> impl Strategy<Value = i32> {
        prop_oneof![-2_i32..12, any::<i32>()]
    }

    proptest! {
        #[test]
        fn an_image_of_any_fields_is_read_without_panicking_and_allocates_what_its_data_backs(
            width in number(),
            height in number(),
            rowstride in number(),
            has_alpha in any::<bool>(),
            bits_per_sample in prop_oneof![Just(8), number()],
            channels in prop_oneof![Just(3), Just(4), number()],
            data in proptest::collection::vec(any::<u8>(), 0..200),
        ) {
            let image = RawImage {
                width,
                height,
                rowstride,
                has_alpha,
                bits_per_sample,
                channels,
                data,
            };
            if let Some(pixels) = image.normalize() {
                // three bytes of data for every four of pixels, at the most
                prop_assert!(pixels.rgba().len() * 3 <= image.data.len() * 4);
            }
        }
    }

    #[test]
    fn pixels_are_premultiplied_when_the_notification_arrives() {
        let half_red = image((2, 1, 8), true, 4, vec![255, 0, 0, 128, 10, 20, 30, 255]);
        let read = incoming(hints(&HashMap::from([("image-data", half_red)])), &[], -1);
        let Some(Image::Pixels(pixels)) = read.image else {
            panic!("no pixels: {:?}", read.image);
        };
        assert_eq!(pixels.rgba(), [128, 0, 0, 128, 10, 20, 30, 255]);
    }

    #[test]
    fn text_is_bounded_and_cleaned_where_a_notification_arrives() {
        let dirty = |text: &str| format!("{text}\u{202e}\u{7}");
        let read = hints(&HashMap::new()).incoming(Arguments {
            app_name: dirty(&"a".repeat(1000)),
            replaces_id: 0,
            app_icon: String::new(),
            summary: dirty("one\ntwo"),
            body: dirty(&format!("line\n{}", "b".repeat(10_000))),
            actions: (0..1000)
                .map(|index| format!("k{index}"))
                .flat_map(|key| [key, "\u{202e}label\n".to_owned()])
                .collect(),
            expire_timeout: -1,
        });
        assert_eq!(read.app_name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(read.summary, "one two");
        assert_eq!(read.body.chars().count(), MAX_TEXT_CHARS);
        assert!(read.body.starts_with("line\nbbb"));
        assert_eq!(read.actions.len(), MAX_ACTIONS);
        assert!(read.actions.iter().all(|action| action.label == "label "));
    }

    #[test]
    fn a_large_image_is_shrunk_to_the_longest_side_and_averaged() {
        // 1024 by 512: a left half of opaque red and a right half of opaque blue
        let (width, height) = (1024_usize, 512_usize);
        let mut data = Vec::with_capacity(width * height * 4);
        for _row in 0..height {
            for column in 0..width {
                let pixel: [u8; 4] = if column < width / 2 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                data.extend_from_slice(&pixel);
            }
        }
        let big = image((1024, 512, 4096), true, 4, data);
        let read = incoming(hints(&HashMap::from([("image-data", big)])), &[], -1);
        let Some(Image::Pixels(pixels)) = read.image else {
            panic!("no pixels: {:?}", read.image);
        };
        assert_eq!((pixels.width(), pixels.height()), (MAX_IMAGE_SIDE, 128));
        assert_eq!(pixels.rgba().get(..4), Some(&[255, 0, 0, 255][..]));
        assert_eq!(
            pixels.rgba().get(pixels.rgba().len() - 4..),
            Some(&[0, 0, 255, 255][..])
        );

        // an odd ratio: every pixel is still averaged from at least one source pixel
        let wide = Pixels::new(1000, 3, &[200; 1000 * 3 * 4]).unwrap();
        let shrunk = wide.shrunk(256).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (256, 1));
        assert!(shrunk.rgba().iter().all(|byte| *byte == 200));
    }

    #[test]
    fn image_data_above_the_byte_cap_is_refused_before_it_is_converted() {
        // 4096 by 4096 RGBA is 64 MiB, the bus's limit for an array
        let big = image((4096, 4096, 16384), true, 4, vec![7; 4096 * 4096 * 4]);
        let read = incoming(hints(&HashMap::from([("image-data", big)])), &[], -1);
        assert!(read.image.is_none());
    }

    #[test]
    fn a_sandboxed_sender_names_no_file_but_keeps_names_and_pixels() {
        let mut named = incoming(Hints::default(), &[], -1);
        named.app_icon = icon("/home/user/Documents/passport.png");
        named.image = icon("file:///home/user/scan.png").map(Image::Icon);
        assert!(named.needs_sandbox_check());
        let mut allowed = incoming(Hints::default(), &[], -1);
        allowed.app_icon = icon("/usr/share/icons/a.png");
        allowed.restrict_for_sandbox(None);
        assert!(allowed.app_icon.is_some() && allowed.origin == Origin::App);

        named.restrict_for_sandbox(Some(Sandbox::default()));
        assert_eq!((named.app_icon, named.image), (None, None));
        assert_eq!(named.origin, Origin::SandboxedApp);

        let mut kept = incoming(Hints::default(), &[], -1);
        kept.app_icon = icon("dialog-information");
        kept.image = Some(Image::Pixels(Pixels::new(1, 1, &[0; 4]).unwrap()));
        assert!(!kept.needs_sandbox_check());
        kept.restrict_for_sandbox(Some(Sandbox::default()));
        assert!(kept.app_icon.is_some() && kept.image.is_some());
    }

    #[test]
    fn image_data_comes_before_image_path_and_icon_data_last() {
        let red = || image((1, 1, 4), true, 4, vec![255, 0, 0, 255]);
        let blue = || image((1, 1, 4), true, 4, vec![0, 0, 255, 255]);
        let first =
            |hints_: HashMap<&str, Variant<'static>>| match incoming(hints(&hints_), &[], -1).image
            {
                Some(Image::Pixels(pixels)) => format!("{:?}", pixels.rgba()),
                Some(Image::Icon(icon)) => format!("{icon:?}"),
                None => "none".into(),
            };
        assert_eq!(
            first(HashMap::from([
                ("icon_data", blue()),
                ("image-path", Variant::from("/a.png")),
                ("image_data", red()),
            ])),
            "[255, 0, 0, 255]"
        );
        assert_eq!(
            first(HashMap::from([
                ("icon_data", blue()),
                ("image-path", Variant::from("/a.png")),
            ])),
            r#"Path("/a.png")"#
        );
        assert_eq!(
            first(HashMap::from([("icon_data", blue())])),
            "[0, 0, 255, 255]"
        );
        // an invalid image doesn't hide the next one
        assert_eq!(
            first(HashMap::from([
                ("image-data", image((2, 2, 8), true, 4, vec![0; 3])),
                ("image-path", Variant::from("dialog-information")),
            ])),
            r#"Name("dialog-information")"#
        );
    }

    #[test]
    fn an_action_key_reaches_the_application_as_it_was_sent() {
        let long = format!("app.open('{}')", "p".repeat(300));
        let read = incoming(
            Hints::default(),
            &[long.as_str(), "Open", "tab\tkey", "Tab", "nul\0key", "Nul"],
            -1,
        );
        let keys: Vec<&str> = read
            .actions
            .iter()
            .map(|action| action.key.as_str())
            .collect();
        assert_eq!(keys, [long.as_str(), "tab\tkey"]);
        let huge = "k".repeat(MAX_KEY_BYTES + 1);
        assert_eq!(
            incoming(Hints::default(), &[huge.as_str(), "Huge"], -1).actions,
            Vec::new()
        );
    }

    #[test]
    fn image_data_over_the_cap_is_read_without_its_bytes() {
        let wire = |len: usize| {
            let entries = HashMap::from([("image-data", image((1, 1, 4), true, 4, vec![1; len]))]);
            hints(&entries)
        };
        let kept = wire(MAX_IMAGE_BYTES);
        assert_eq!(
            kept.image_data.map(|raw| raw.data.len()),
            Some(MAX_IMAGE_BYTES)
        );
        let refused = wire(MAX_IMAGE_BYTES + 1);
        assert_eq!(refused.image_data.map(|raw| raw.data.len()), Some(0));
    }

    #[test]
    fn a_synchronous_tag_asks_for_the_sandbox_check() {
        let tagged = Incoming {
            tag: Some("volume".into()),
            ..incoming(Hints::default(), &[], -1)
        };
        assert!(tagged.needs_sandbox_check());
        assert!(!incoming(Hints::default(), &[], -1).needs_sandbox_check());
    }

    #[test]
    fn a_replacement_or_a_tag_alone_needs_the_sandbox_check() {
        let plain = || incoming(hints(&HashMap::new()), &[], -1);
        assert!(!plain().needs_sandbox_check());
        let mut replacing = plain();
        replacing.replaces = Some(NotificationId(3));
        assert!(replacing.needs_sandbox_check());
        let mut tagged = plain();
        tagged.tag = Some("volume".into());
        assert!(tagged.needs_sandbox_check());
        let by_file = incoming(
            hints(&HashMap::from([(
                "image-path",
                Variant::from("file:///tmp/a.png"),
            )])),
            &[],
            -1,
        );
        assert!(by_file.needs_sandbox_check());
        let mut by_name = plain();
        by_name.app_icon = Some(Icon::Name("mail".into()));
        assert!(!by_name.needs_sandbox_check());
        let mut by_path = plain();
        by_path.app_icon = Some(Icon::Path("/tmp/a.png".into()));
        assert!(by_path.needs_sandbox_check());
    }

    #[test]
    fn raw_pixels_in_any_of_the_three_hints_are_pixels() {
        assert!(!hints(&HashMap::new()).has_pixels());
        for name in ["image-data", "image_data", "icon_data"] {
            let found = hints(&HashMap::from([(
                name,
                image((1, 1, 4), true, 4, vec![0; 4]),
            )]));
            assert!(found.has_pixels(), "{name}");
        }
    }

    #[test]
    fn the_inline_reply_is_kept_after_the_most_actions_and_no_more_are() {
        let mut flat: Vec<String> = (0..MAX_ACTIONS)
            .flat_map(|index| [format!("key{index}"), format!("label{index}")])
            .collect();
        flat.extend([INLINE_REPLY.to_owned(), "Reply".to_owned()]);
        flat.extend(["extra".to_owned(), "Extra".to_owned()]);
        let (actions, reply) = split_actions(flat, "Type…");
        assert_eq!(actions.len(), MAX_ACTIONS);
        assert_eq!(reply.map(|reply| reply.label), Some("Reply".to_owned()));
    }
}
