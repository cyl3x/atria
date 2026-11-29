//! The notifications service: the desktop's notification server, `org.freedesktop.Notifications`
//! (Desktop Notifications Specification 1.2, with KDE's inline-reply extension), its history, and
//! do-not-disturb.
//!
//! [`Notifications`] is an actor on atria-core's runtime and publishes one
//! [`NotificationsState`] snapshot.
//! The server runs on zbus on the services runtime, on the bus address it's given, while a `Logic`
//! window places [`NotificationServer`]. The history is in memory only: a restart starts it empty.
//! Do-not-disturb and the next id survive restarts in a JSON file whose path it's given too.
//! D-Bus types stay private: the state is plain data. How notifications look, icon-theme lookup,
//! and sounds aren't this crate's. The crate also owns the `Notifications` global of the
//! `@atria` library: [`NotificationsView`] is what it shows, and `ui/notifications.slint` is
//! generated from it.
//!
//! # Notes
//!
//! - **Server:** `org.freedesktop.Notifications` at `/org/freedesktop/Notifications`, Desktop
//!   Notifications Specification 1.2: `Notify`, `CloseNotification` (an id the server doesn't keep
//!   is an error, as the specification says), `GetCapabilities`, `GetServerInformation`
//!   (`atria`, `atria`, the crate's version, `1.2`); signals `NotificationClosed`,
//!   `ActionInvoked`, `ActivationToken`, and KDE's inline-reply extension: the action keyed
//!   `inline-reply` becomes the reply field (its label for the send button, the
//!   `x-kde-reply-placeholder-text` hint for the placeholder), and the text goes back as
//!   `NotificationReplied`.
//! - **Ownership:** each notification records the unique name that sent it. Its signals
//!   (`NotificationClosed`, `ActionInvoked`, `ActivationToken`, `NotificationReplied`) go to that
//!   name alone, and only it may close it (`CloseNotification` is an error for anyone else).
//!   A `replaces_id` from another connection replaces it when the `app_name` is the same (each
//!   `notify-send -r` is a new connection), and the replacer becomes the owner; a different
//!   `app_name` gets a new id, and a sandboxed sender's `replaces_id` replaces only a notification
//!   of its own connection. The shell's own notifications have no sender: nobody is told
//!   about them and the bus can't replace or close them, and only they have
//!   [`Notification::own`].
//! - **Sandboxed senders:** a sender is sandboxed when the bus names its process
//!   (`GetConnectionCredentials`) and `/proc/<pid>/root/.flatpak-info` exists or its cgroup names
//!   a `snap.*` unit, as xdg-desktop-portal decides it; a process that can't be looked at counts
//!   as sandboxed. Its `app_icon` and `image-path` are kept only as icon names: the shell isn't
//!   sandboxed and would show a file the sandbox can't read to an app that may record the screen.
//!   Its application is its sandbox's (the Flatpak id, or `<snap>_<app>`), whatever `desktop-entry`
//!   says. The check runs only for a call that names a file or a `desktop-entry`, replaces a
//!   notification, or carries a `synchronous` tag.
//! - **Caps:** at most 64 notifications are open, 16 per sender. Over a cap, the oldest
//!   non-critical one closes as expired (reason 1) and stays in the history without its actions;
//!   when all are critical, the oldest of the sender over its share. `image-data` above 8 MiB is
//!   refused without being copied, and a larger image than 256 pixels on its longer side is
//!   shrunk on arrival, on the blocking pool. At most 8 actions are kept, and text is bounded and
//!   cleaned (`atria_core::bounded`). An action key goes back to the application as it was sent,
//!   so one over 4 KiB, or with a NUL, drops its action.
//! - **Capabilities:** `actions`, `body`, `icon-static`, `inline-reply`, `persistence`. Not
//!   `body-markup`: the body is plain text, so applications send none and nothing is stripped. Not
//!   `action-icons` (no icon lookup) or `sound`.
//! - **Calls in order:** the interface doesn't spawn a task per call (`spawn = false`), so an
//!   application's `CloseNotification` can't overtake its `Notify`. A call is read into plain data
//!   on zbus's task and answered by the actor, which owns the notifications. A handler never waits
//!   for a reply on the serving connection (zbus's reader waits for the handler once its queue of
//!   calls is full, and would never read the reply): the credentials lookups go over a second
//!   connection, made when the first call needs one, and calls give up after five seconds.
//! - **The server** is [`NotificationServer`], an element a `Logic` window places: the name is
//!   owned and the objects served only while one is placed, and it survives every bar hiding.
//!   Without one the history and do-not-disturb stay and no application's notification arrives.
//!   The name is requested with `ALLOW_REPLACEMENT`, queueing. While another server owns it,
//!   the service is `Available` with `serving: false` in its state, and receives nothing; the bus
//!   hands it the name when that server leaves (`NameAcquired`). A server that requests the name
//!   with `REPLACE_EXISTING` takes it (`NameLost`) until it leaves. The service doesn't request
//!   `REPLACE_EXISTING` itself: a server already running keeps the name. The connection closes
//!   when the last element goes, so a placement later doesn't queue behind it. The bus news about
//!   the name is followed whether or not a window reads anything: its readers are applications.
//! - **Hints:** `urgency` (a byte; other integer types are accepted), `resident`, `transient`,
//!   `desktop-entry`, `value` (an integer, clamped to 0 to 100) and `category`, `image-data`,
//!   `image_data`, `icon_data`, `image-path`, `x-kde-reply-placeholder-text`, and the tags
//!   `x-canonical-private-synchronous`, `private-synchronous` and `synchronous` (strings, the first
//!   present and non-empty counts); others are ignored, and one of the wrong type counts as
//!   missing. They deserialize into typed fields, so image data arrives as one slice of bytes:
//!   element by element, it would cost the services thread tens of milliseconds a picture.
//! - **Images:** the first valid one of `image-data`, `image_data`, `image-path`, `icon_data`, the
//!   specification's precedence, with `app_icon` kept apart. Pixel data honours the rowstride (rows
//!   may be padded, and GdkPixbuf doesn't pad the last one) and is packed into RGBA, 8 bits per
//!   channel; data that doesn't fit its fields is dropped. `app_icon` and `image-path` are a file
//!   (an absolute path, or a decoded `file://` URI) or an icon name kept as text; the UI looks
//!   names up.
//! - **Ids** start at 1 and continue across restarts, in blocks of 1024 that are saved before
//!   their first id is handed out, so not even a crash gives an id twice; after `u32::MAX` they
//!   wrap to 1, skipping ids still in use. A `replaces_id` the server keeps, open or in the
//!   history, is replaced in place: same id and position, everything else new, a banner again, and
//!   so is the newest open
//!   notification with the same `synchronous` tag (see Hints) and `app_name`, under the same
//!   sandbox rule; any other gets a new id.
//! - **Expiry:** only a banner expires. `-1` means 5 s for low urgency and 10 s for normal, `0`
//!   never, and a critical notification never expires. Each banner has its own deadline; the actor
//!   sleeps until the earliest, so an idle server has no timer. At the deadline the banner ends and
//!   the notification stays open, with its actions and reply, until the user dismisses it (reason
//!   2), its application closes it (reason 3), or a cap closes it. A transient notification closes
//!   at its deadline instead (`NotificationClosed`, reason 1) and is dropped. This is what
//!   `persistence` promises: an application that gets no `NotificationClosed` can still replace or
//!   close the notification, and the user can still click it in a notification centre.
//! - **Hold:** [`NotificationHold`], an element placed in any shown window, stops every deadline,
//!   so a banner the user hovers, or one a config hides behind a panel, stays. When the last
//!   element goes each banner gets the time it had left, at least 2 s.
//! - **Limit:** `max-banners` of [`NotificationServer`] makes a banner past it wait (`banner`
//!   false, no timer) until one leaves, in arrival order; its timer then starts with its whole
//!   time. `low-timeout` and `normal-timeout` set the time of a banner that asks for the default.
//! - **Linger:** [`NotificationLinger`] (its `duration` the longest of the elements in shown
//!   windows) keeps a banner that left (expired, dismissed, closed by its application,
//!   seen, or closed by a cap) in `banners` as a `leaving` row, in its place, for that long, so a
//!   banner can fade out. A dismissed notification is out of the history at once; only its row
//!   lingers. A hold doesn't hold a leaving row, and a replacement is a current banner again. One
//!   timer serves every row, and none runs while no row is leaving.
//! - **Dismissing** (the user) removes a notification from banners and history, with reason 2 if
//!   it's still open; `CloseNotification` (the application) does the same with reason 3. An invoked
//!   action sends `ActivationToken` (when the window has a token) and `ActionInvoked`, a reply
//!   `NotificationReplied`; unless the notification is resident, it's then removed with reason 2.
//! - **Do-not-disturb:** notifications arrive without a banner, except critical ones, and without a
//!   deadline unless they're transient; turning it on ends every banner but critical ones, and
//!   turning it off brings none back. Timeouts run as usual.
//! - **Seen:** `Notifications.mark-seen()` ends every banner now showing, critical ones too, and
//!   nothing else: the notifications stay open with their actions. A config calls it when its
//!   notification centre closes, so what the centre showed doesn't pop up again; there's no
//!   per-notification `seen` flag, since a banner is by definition what hasn't been seen yet and
//!   `banner` already carries that.
//! - **The shell's own:** `Notifications.notify(…)` adds a notification as `atria` with no actions
//!   and the default timeout of its urgency (none when critical), straight into the store: it
//!   takes the next id, pops up, and is held back by do-not-disturb like any other.
//!   `Notifications.dismiss-group(id)` dismisses every notification in the group of one (its
//!   desktop entry, else its `app_name`, as `group-index` counts), each sender hearing reason 2.
//! - **Persistence:** the history is in memory only: every start begins empty, and a run that
//!   restarts inside the process (the bus went away) starts empty too. What survives is a setting
//!   and a counter, in the file the config names, `$XDG_STATE_HOME/atria/notifications.json`
//!   ([`NotificationsConfig::default_settings`]): do-not-disturb and the end of the block of ids
//!   the run hands out. It's written on tokio's blocking pool after a do-not-disturb change and
//!   when a block of ids is reserved, atomically: a temporary file (mode 0600) in the same
//!   directory, renamed over the old one. A file that can't be read or parsed is logged and the
//!   defaults apply; the next write replaces it. Fields it doesn't know are ignored and dropped by
//!   the next write.
//! - **Lease:** `LeaseDoNotDisturb { on, duration }` and `ReleaseDoNotDisturb`; the lease is
//!   `leases/do-not-disturb.json` next to the settings file. `SetDoNotDisturb` ends a lease and
//!   wins; at the start a saved lease is settled against the saved value.
//!   `NotificationsState::do_not_disturb_lease` publishes it.
//! - **Recovery:** every error is `Retry`, such as a bus that can't be reached or that closes the
//!   connection.

mod error;
mod hints;
mod server;
mod service;
mod settings;
mod state;
mod store;
mod view;

pub use error::Error;
pub use service::{Notifications, NotificationsConfig};
pub use state::{
    Action, Icon, Image, InlineReply, Notification, NotificationId, NotificationsState, Pixels,
    Urgency,
};
pub use view::{
    Dismiss, DismissAll, DismissGroup, Invoke, LeaseDoNotDisturb, MarkSeen, NotificationHold,
    NotificationImages, NotificationLinger, NotificationRow, NotificationServer, NotificationsView,
    Notify, ReleaseDoNotDisturb, Reply, SetDoNotDisturb,
};
