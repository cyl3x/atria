//! The published state: the notifications the server keeps, and do-not-disturb.

use std::fmt;
use std::path::PathBuf;
use std::time::SystemTime;

pub use atria_core::Pixels;
use atria_core::definition::Shape;
use atria_lease::Held;

/// A notification's id: what `Notify` returned to the application, and what the server's signals
/// carry. Never 0. The counter continues across restarts; an id is handed out again only after it
/// wraps past `u32::MAX`, and never while the server keeps that notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Shape)]
#[shape(transparent)]
pub struct NotificationId(pub u32);

impl fmt::Display for NotificationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The notifications service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationsState {
    /// The notifications the server keeps, newest first: those still open and the history.
    ///
    /// A notification an application replaces keeps its place (and its id), so a banner that
    /// updates doesn't move.
    pub notifications: Vec<Notification>,
    /// The rows of the banner list, newest first: the notifications whose
    /// [`banner`](Notification::banner) is set, and those whose banner left within the linger a
    /// placed [`NotificationLinger`](crate::NotificationLinger) asks for, in their places, with
    /// [`leaving`](Notification::leaving) set. A leaving one that was dismissed is no longer in
    /// `notifications`.
    pub banners: Vec<Notification>,
    /// Whether do-not-disturb is on: new notifications go to the history without a banner, except
    /// critical ones. Kept across restarts.
    pub do_not_disturb: bool,
    /// The lease on do-not-disturb, while one is held (`LeaseDoNotDisturb`); it ends by
    /// putting back what do-not-disturb was, unless someone else set it meanwhile.
    pub do_not_disturb_lease: Option<Held>,
    /// Whether this server owns `org.freedesktop.Notifications`, so applications' notifications
    /// reach it. `false` while another server holds the name: this one waits in the bus's queue and
    /// takes over once that one leaves. Actions work either way.
    pub serving: bool,
}

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// Its id, the same for as long as the notification exists, replacements included: the key to
    /// keep rows by.
    pub id: NotificationId,
    /// The sending application's name, as it gave it, as one line of at most 256 characters
    /// without control or bidirectional characters. May be empty.
    pub app_name: String,
    /// The application's icon as it gave it (`app_icon`), not looked up in an icon theme.
    pub app_icon: Option<Icon>,
    /// What happened, in one line (at most 256 characters, cleaned as the application name is).
    pub summary: String,
    /// More text; may be empty. Plain text: the server doesn't advertise `body-markup`, so
    /// applications send none, and the body is kept as given but for its length (at most 4096
    /// characters) and its control and bidirectional characters, which are removed.
    pub body: String,
    /// The actions the user can invoke, in the application's order; the one keyed `default` is
    /// meant for a click on the notification itself. Empty once the notification is closed (a cap
    /// closed it): the application has been told it's gone and no longer listens.
    pub actions: Vec<Action>,
    /// How urgent it is.
    pub urgency: Urgency,
    /// When it arrived, or when it was last replaced.
    pub timestamp: SystemTime,
    /// The image to show, from the first hint present and valid of `image-data`, `image_data`,
    /// `image-path`, and `icon_data`, the specification's order of precedence. Pixels are dropped
    /// when a cap closes the notification, so the history doesn't hold them.
    pub image: Option<Image>,
    /// The inline reply the application offers (the `inline-reply` extension). `None` once the
    /// notification is closed, as for [`actions`](Self::actions).
    pub reply: Option<InlineReply>,
    /// The application's desktop entry (`desktop-entry` hint), its file name without `.desktop`:
    /// an icon to fall back on when [`app_icon`](Self::app_icon) is missing.
    pub desktop_entry: Option<String>,
    /// How far along the task it reports is, 0 to 100 (`value` hint); `None` without one.
    pub progress: Option<i32>,
    /// The kind of notification (`category` hint), such as `im.received`; empty without one.
    pub category: String,
    /// Whether it's shown as a banner now: from its arrival (unless do-not-disturb holds it back)
    /// until its timeout. It stays in the history afterwards unless it's transient.
    pub banner: bool,
    /// Whether its banner has left and the row stays only for the linger: set only on the rows of
    /// [`NotificationsState::banners`], never in `notifications`. Then `banner` is false.
    pub leaving: bool,
    /// Whether the shell itself posted it (`Notifications.notify`), not an application. An
    /// application can name itself `atria` and send any text; this flag, set only on the
    /// shell's own, is what a config trusts to tell them apart.
    pub own: bool,
}

impl Notification {
    /// What groups notifications: the desktop entry, else the application's name, else nothing
    /// (the empty key). `group-index`, `group-size` and `dismiss-group` all go by it.
    pub(crate) fn group_key(&self) -> &str {
        self.desktop_entry
            .as_deref()
            .filter(|entry| !entry.is_empty())
            .unwrap_or(&self.app_name)
    }
}

/// A button of a notification: invoking it tells the application `id`.
// `id` is what `Invoke` takes as its `action-id`.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
#[shape(name = "NotificationAction")]
pub struct Action {
    /// The application's key for the action; `default` is the notification's own click.
    #[shape(rename = "id")]
    pub key: String,
    /// The text of the button.
    pub label: String,
}

/// The inline reply a notification offers: a text field whose text goes back to the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineReply {
    /// The text for the send button, the label of the application's `inline-reply` action.
    pub label: String,
    /// The text to show in the empty field (`x-kde-reply-placeholder-text` hint); may be empty.
    pub placeholder: String,
}

/// How much a notification asks for attention (`urgency` hint): a critical one neither expires nor
/// waits for do-not-disturb to end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NotificationUrgency")]
pub enum Urgency {
    /// Low, such as "joined the network".
    Low,
    /// Normal, the default.
    #[default]
    Normal,
    /// Critical, such as "battery almost empty". Never expires, and pops up despite
    /// do-not-disturb.
    Critical,
}

/// An icon or image as the application named it, not looked up yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Icon {
    /// A file: an absolute path, or a `file://` URI decoded into one.
    Path(PathBuf),
    /// A name in the freedesktop icon theme, such as `dialog-information`.
    Name(String),
}

/// A notification's image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    /// Pixels the application sent (`image-data`, or its older names).
    Pixels(Pixels),
    /// A file or an icon name (`image-path`).
    Icon(Icon),
}
