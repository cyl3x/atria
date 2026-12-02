//! What the `Notifications` global shows: the view types its `.slint` file is generated from, the
//! projection from the published [`NotificationsState`] onto them, its actions and its activities.

use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use atria_core::definition::{Action, Activity, Context, Project, Shape, View};
use atria_core::{Cached, Image as ShownImage, ImageCache};
use atria_lease::Held;

use crate::state::{
    Action as NotificationButton, Icon, Image, Notification, NotificationId, NotificationsState,
    Urgency,
};

/// A notification as the shell shows it.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "Notification")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per fact a config or the store reads"
)]
pub struct NotificationRow {
    /// Stable while it exists, also when the application replaces its content.
    pub id: NotificationId,
    /// The name of the application that sent it.
    pub app_name: String,
    /// The application's icon, an icon name or a file's path; empty for none.
    pub icon: String,
    /// Its one-line title.
    pub summary: String,
    /// Plain text: the server announces no markup, so applications send none.
    pub body: String,
    /// The buttons, in the order the application sent them.
    pub actions: Vec<NotificationButton>,
    /// How much it asks for attention.
    pub urgency: Urgency,
    /// When it arrived or was last replaced, in seconds since the Unix epoch (`Clock.now`'s unit).
    pub time: f64,
    /// The picture it came with as pixels; empty when it has none, it's a name or file, or a cap
    /// closed the notification.
    pub image: ShownImage,
    /// The picture it came with as an icon name or file's path, for `Icons.notification-icon`; empty
    /// when it has none or it's pixels.
    pub image_icon: String,
    /// Whether the application takes a reply typed into the notification.
    pub reply_accepted: bool,
    /// The text of the reply's send button.
    pub reply_label: String,
    /// The placeholder text of the reply field.
    pub reply_placeholder: String,
    /// The application's desktop entry, such as `org.mozilla.firefox`; empty when unknown.
    pub desktop_entry: String,
    /// How far along the task it reports is, 0 to 1, such as a download or a volume change;
    /// meaningful only while `has-progress` is true.
    pub progress: Option<f64>,
    /// What kind it is, as the application sent it, such as `im.received` or `device.added`;
    /// empty without one.
    pub category: String,
    /// Where it stands among the notifications of its application, newest first: 0 for the
    /// newest. An application is its desktop entry, else its name, else none: notifications
    /// without either form one group. Lets a list show one entry per application without
    /// looking through the others.
    pub group_index: u32,
    /// How many notifications its application has in `Notifications.notifications`.
    pub group_size: u32,
    /// Whether it shows as a banner now: new, not yet expired or dismissed, and not held back by
    /// do-not-disturb. The notification stays open after its banner ends, with its actions. With
    /// `NotificationServer.max-banners` set, a banner past the limit is false while it waits for a
    /// slot, and true once it shows.
    pub banner: bool,
    /// Whether its banner has left and the row stays in `Notifications.banners` only for the
    /// linger a placed `NotificationLinger` asks for, so a banner can fade out; `banner` is false
    /// then. Always false in `Notifications.notifications`.
    pub leaving: bool,
    /// Whether the shell itself posted it (`Notifications.notify`), not an application. Any
    /// application can send `atria` as its name, so a config that shows the shell's own
    /// messages differently, or trusts their text, goes by this.
    pub own: bool,
}

/// What the `Notifications` view shares on the UI thread: the pictures made from the pixels
/// notifications came with, made once while the same pixels come, and gone with their notification.
#[derive(Debug)]
pub struct NotificationImages {
    pictures: ImageCache<NotificationId>,
}

impl Default for NotificationImages {
    fn default() -> Self {
        Self {
            pictures: ImageCache::new("notifications (images)"),
        }
    }
}

impl Context for NotificationImages {
    fn caches(&self, each: &mut dyn FnMut(&dyn Cached)) {
        each(&self.pictures);
    }
}

/// The desktop's notifications, from the notifications service: the notification server on the
/// session bus, with its history and do-not-disturb. The server owns the bus name only while a
/// `Logic` window places `NotificationServer {}`.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Notifications",
    availability,
    context = NotificationImages,
    available_doc = "Whether the service runs; it doesn't while the session bus can't be reached with a `NotificationServer` placed. The rest is empty while it doesn't."
)]
pub struct NotificationsView {
    /// Whether it's the desktop's notification server: false while no `NotificationServer` is
    /// placed, and while another server holds the name.
    pub serving: bool,
    /// Newest first: the banners and the history alike. Rows are keyed by `id`.
    #[view(key = id, long)]
    pub notifications: Vec<NotificationRow>,
    /// The notifications that show as banners now, newest first: those of `notifications` whose
    /// `banner` is set and the ones whose banner has left within the linger a placed
    /// `NotificationLinger` asks for, in their places, with `leaving` set. A dismissed one leaves
    /// `notifications` at once but lingers here.
    #[view(key = id)]
    pub banners: Vec<NotificationRow>,
    /// Whether do-not-disturb is on: banners are held back, except critical ones. Kept across
    /// restarts.
    pub do_not_disturb: bool,
    /// Whether a lease holds do-not-disturb: `lease-do-not-disturb` was called and neither
    /// `release-do-not-disturb`, its end, nor a `set-do-not-disturb` has ended it.
    pub do_not_disturb_leased: bool,
    /// When the lease ends, in seconds since the Unix epoch (`Clock.now`'s unit); meaningful while
    /// `has-do-not-disturb-lease-end`.
    #[view(has_doc = "Whether the lease ends by itself: it was taken with a duration.")]
    pub do_not_disturb_lease_end: Option<f64>,
}

/// Makes the shell the desktop's notification server while it exists: it owns
/// `org.freedesktop.Notifications` and answers the applications' calls, also while every bar is
/// hidden. Without one the history and do-not-disturb stay, and no application's notification
/// arrives.
///
/// It also sets how long banners stay and how many show at once.
#[derive(Debug, Clone, PartialEq, Activity)]
#[activity(logic)]
pub struct NotificationServer {
    /// How long a low-urgency banner stays when its application asks for the default. A timeout
    /// the application names wins, and a critical banner never expires. Applies to banners that
    /// arrive after it is set.
    #[join(max)]
    pub low_timeout: Duration,
    /// How long a normal-urgency banner stays when its application asks for the default, as
    /// `low-timeout` does.
    #[join(max)]
    pub normal_timeout: Duration,
    /// How many banners show at once, 10 unless set; 0 for no limit, which gives way to another
    /// element's number. A newer banner past the limit waits with `banner` false and no timer
    /// running, and shows once one leaves, in arrival order, with its whole time. A banner that
    /// starts to leave, lingering or not, frees its slot. One that ends while it waits
    /// (do-not-disturb, `mark-seen`, a dismissal) never shows. A critical banner never expires, so
    /// with a limit of 1 it keeps the later banners waiting until it is dismissed. Lowering the
    /// limit keeps the banners that already show.
    #[join(max)]
    pub max_banners: i32,
}

impl Default for NotificationServer {
    fn default() -> Self {
        Self {
            low_timeout: crate::store::LOW_TIMEOUT,
            normal_timeout: crate::store::NORMAL_TIMEOUT,
            max_banners: 10,
        }
    }
}

/// Holds the banners while it exists: no banner expires, and when the last one goes each banner
/// gets the time it had left, at least two seconds. Place it where something keeps banners from
/// being read: `if area.has-hover: NotificationHold {}` on the banner stack, or
/// `if State.panel != "": NotificationHold {}` where panels cover or hide it.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
pub struct NotificationHold;

/// Keeps a banner that has left (expired, dismissed, closed by its application, seen) in
/// `banners` with `leaving` set for `duration`, so the banner can fade out; without one it goes
/// at once. It holds no banner back: `NotificationHold` is for current ones. Bind `duration` to
/// the fade's: `NotificationLinger { duration: Theme.animation-duration; }`.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
pub struct NotificationLinger {
    /// How long a banner that left stays.
    #[join(max)]
    pub duration: Duration,
}

/// Removes a notification, banner and history alike.
#[derive(Debug, Action)]
#[action(command)]
pub struct Dismiss {
    /// The notification.
    pub notification_id: NotificationId,
}

/// Removes every notification, banners and history alike.
#[derive(Debug, Action)]
#[action(command)]
pub struct DismissAll;

/// Removes every notification in the group of `notification-id` (the one `group-index` and
/// `group-size` count), as `dismiss` does for one: each sender hears that the user
/// dismissed it. Nothing happens for an unknown id.
#[derive(Debug, Action)]
#[action(command)]
pub struct DismissGroup {
    /// A notification of the group.
    pub notification_id: NotificationId,
}

/// Posts a notification of the config's own: its `app-name` is `atria` and it has no actions.
/// It pops up, expires and is held back by do-not-disturb as any other, and stays in the list
/// after its banner expires. A critical one never expires.
#[derive(Debug, Action)]
#[action(command)]
pub struct Notify {
    /// Its one-line title.
    pub summary: String,
    /// Plain text; may be empty.
    pub body: String,
    /// An icon name or a file's path; empty for none.
    pub icon: String,
    /// How much it asks for attention.
    pub urgency: Urgency,
}

/// Invokes the action `action-id` of notification `notification-id`; the notification goes
/// unless the application keeps it. The application is sent an xdg-activation token for the
/// window that called with it (`ActivationToken`, before `ActionInvoked`), which most
/// applications raise their window with. Nothing happens when the notification doesn't offer
/// the action.
#[derive(Debug, Action)]
#[action(command, activates)]
pub struct Invoke {
    /// The notification.
    pub notification_id: NotificationId,
    /// The action's `id`.
    pub action_id: String,
    /// The activation token the window got.
    #[action(token)]
    pub token: Option<String>,
}

/// Sends `text` as the inline reply to `notification-id`. Nothing happens when it offers none.
#[derive(Debug, Action)]
#[action(command)]
pub struct Reply {
    /// The notification.
    pub notification_id: NotificationId,
    /// What the user wrote.
    pub text: String,
}

/// Ends every banner now showing, critical ones included, without closing any notification:
/// call it when a notification centre closes, so what it showed doesn't pop up again.
/// Banners that arrive afterwards show as usual.
#[derive(Debug, Action)]
#[action(command)]
pub struct MarkSeen;

/// Turns do-not-disturb on or off.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetDoNotDisturb {
    /// Whether do-not-disturb is on.
    pub enabled: bool,
}

/// Turns do-not-disturb on or off (`enabled`) for `duration`, or until `release-do-not-disturb`
/// when it is 0. When the lease ends, do-not-disturb goes back to what it was, unless it was set by
/// `set-do-not-disturb` meanwhile: that ends the lease and wins. Taking a lease over a
/// lease keeps the first one's value to go back to. The lease survives a restart of the
/// shell, which resumes it.
#[derive(Debug, Action)]
#[action(command)]
pub struct LeaseDoNotDisturb {
    /// Whether do-not-disturb is to be on while the lease lasts.
    pub enabled: bool,
    /// How long it lasts, 0 until released.
    pub duration: Duration,
}

/// Ends the lease now; does nothing without one.
#[derive(Debug, Action)]
#[action(command)]
pub struct ReleaseDoNotDisturb;

impl Project<NotificationsState> for NotificationsView {
    /// What the global shows of the notifications. Pictures come from `images`, made once per
    /// notification while the pixels stay the same.
    fn project(state: &NotificationsState, images: &NotificationImages) -> Self {
        let groups = groups(&state.notifications);
        let rows: Vec<NotificationRow> = state
            .notifications
            .iter()
            .zip(&groups)
            .map(|(notification, group)| row(notification, *group, images))
            .collect();
        let by_id: HashMap<NotificationId, Group> = state
            .notifications
            .iter()
            .map(|notification| notification.id)
            .zip(groups)
            .collect();
        let banners = state
            .banners
            .iter()
            .map(|notification| {
                // a dismissed notification is in no group any more
                let group = by_id
                    .get(&notification.id)
                    .copied()
                    .unwrap_or(Group { index: 0, size: 1 });
                row(notification, group, images)
            })
            .collect();
        Self {
            serving: state.serving,
            notifications: rows,
            banners,
            do_not_disturb: state.do_not_disturb,
            do_not_disturb_leased: state.do_not_disturb_lease.is_some(),
            do_not_disturb_lease_end: state
                .do_not_disturb_lease
                .as_ref()
                .and_then(Held::ends_at_seconds),
        }
    }
}

fn row(notification: &Notification, group: Group, images: &NotificationImages) -> NotificationRow {
    let reply = notification.reply.as_ref();
    NotificationRow {
        id: notification.id,
        app_name: notification.app_name.clone(),
        icon: notification
            .app_icon
            .as_ref()
            .map(icon_text)
            .unwrap_or_default(),
        summary: notification.summary.clone(),
        body: notification.body.clone(),
        actions: notification.actions.clone(),
        urgency: notification.urgency,
        time: notification
            .timestamp
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64()),
        image: picture(notification, images),
        image_icon: match &notification.image {
            Some(Image::Icon(icon)) => icon_text(icon),
            _ => String::new(),
        },
        reply_accepted: reply.is_some(),
        reply_label: reply.map(|reply| reply.label.clone()).unwrap_or_default(),
        reply_placeholder: reply
            .map(|reply| reply.placeholder.clone())
            .unwrap_or_default(),
        desktop_entry: notification.desktop_entry.clone().unwrap_or_default(),
        progress: notification
            .progress
            .map(|percent| f64::from(percent) / 100.0),
        category: notification.category.clone(),
        group_index: count(group.index),
        group_size: count(group.size),
        banner: notification.banner,
        leaving: notification.leaving,
        own: notification.own,
    }
}

/// The notification's picture from its pixels; empty when it has none.
fn picture(notification: &Notification, images: &NotificationImages) -> ShownImage {
    let Some(Image::Pixels(pixels)) = &notification.image else {
        return ShownImage::default();
    };
    ShownImage(Some(images.pictures.picture(notification.id, pixels)))
}

/// A notification's place among those of its application.
#[derive(Clone, Copy)]
struct Group {
    index: usize,
    size: usize,
}

/// Each notification's place among those of its application, in the list's order.
fn groups(notifications: &[Notification]) -> Vec<Group> {
    let mut sizes: HashMap<&str, usize> = HashMap::new();
    for notification in notifications {
        *sizes.entry(notification.group_key()).or_default() += 1;
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    notifications
        .iter()
        .map(|notification| {
            let key = notification.group_key();
            let index = seen.entry(key).or_default();
            let group = Group {
                index: *index,
                size: sizes.get(key).copied().unwrap_or_default(),
            };
            *index += 1;
            group
        })
        .collect()
}

fn count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn icon_text(icon: &Icon) -> String {
    match icon {
        Icon::Path(path) => path.display().to_string(),
        Icon::Name(name) => name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use atria_core::definition::{
        Callback as _, Contexts, GlobalDef, Service as _, Shown, Value, check_generated,
    };
    use atria_test_support::Properties;

    use super::*;
    use crate::Notifications;
    use crate::state::{InlineReply, Pixels};

    fn global() -> GlobalDef {
        Notifications::definition()
            .globals
            .into_iter()
            .next()
            .unwrap()
    }

    fn notification(app: &str, entry: Option<&str>) -> Notification {
        Notification {
            id: NotificationId(0),
            app_name: app.into(),
            app_icon: None,
            summary: String::new(),
            body: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            timestamp: UNIX_EPOCH,
            image: None,
            reply: None,
            desktop_entry: entry.map(Into::into),
            progress: None,
            category: String::new(),
            banner: false,
            leaving: false,
            own: false,
        }
    }

    fn full() -> Notification {
        Notification {
            id: NotificationId(7),
            app_name: "app".into(),
            app_icon: Some(Icon::Name("mail".into())),
            summary: "summary".into(),
            body: "body".into(),
            actions: vec![NotificationButton {
                key: "default".into(),
                label: "Open".into(),
            }],
            urgency: Urgency::Critical,
            timestamp: UNIX_EPOCH + Duration::from_millis(1_700_000_000_900),
            image: Some(Image::Pixels(Pixels::new(1, 1, &[255; 4]).unwrap())),
            reply: Some(InlineReply {
                label: "Send".into(),
                placeholder: "Reply…".into(),
            }),
            desktop_entry: Some("org.example.App".into()),
            progress: Some(40),
            category: "im.received".into(),
            banner: true,
            leaving: false,
            ..notification("", None)
        }
    }
    fn images() -> NotificationImages {
        NotificationImages::default()
    }

    #[test]
    fn a_notification_shows_with_its_application_group_and_its_picture() {
        let state = NotificationsState {
            notifications: vec![full(), notification("app", None)],
            serving: true,
            do_not_disturb: true,
            ..NotificationsState::default()
        };
        let images = images();
        let view = NotificationsView::project(&state, &images);
        assert!(view.serving && view.do_not_disturb && !view.do_not_disturb_leased);
        assert_eq!(view.do_not_disturb_lease_end, None);
        let row = &view.notifications[0];
        assert_eq!(row.id, NotificationId(7));
        assert_eq!(row.icon, "mail");
        assert_eq!(
            row.actions,
            [NotificationButton {
                key: "default".into(),
                label: "Open".into()
            }]
        );
        assert_eq!(row.urgency, Urgency::Critical);
        assert_eq!(row.time, 1_700_000_000.9);
        assert!(row.image.0.is_some());
        assert_eq!(row.image_icon, "");
        assert!(row.reply_accepted);
        assert_eq!(
            (row.reply_label.as_str(), row.reply_placeholder.as_str()),
            ("Send", "Reply…")
        );
        assert_eq!(row.desktop_entry, "org.example.App");
        assert_eq!(row.progress, Some(0.4));
        assert_eq!(row.category, "im.received");
        assert!(!row.own);
        assert_eq!((row.group_index, row.group_size), (0, 1));
        let plain = &view.notifications[1];
        assert!(!plain.reply_accepted && plain.image.0.is_none());
        assert_eq!(plain.desktop_entry, "");
        assert_eq!(images.pictures.stats().entries, 1);
    }

    #[test]
    fn an_icon_image_is_its_text_and_not_a_picture() {
        let mut icon = full();
        icon.image = Some(Image::Icon(Icon::Path("/tmp/a.png".into())));
        let state = NotificationsState {
            notifications: vec![icon],
            ..NotificationsState::default()
        };
        let view = NotificationsView::project(&state, &images());
        assert_eq!(view.notifications[0].image_icon, "/tmp/a.png");
        assert_eq!(view.notifications[0].image, ShownImage::default());
    }

    #[test]
    fn the_banners_are_the_notifications_that_pop_up() {
        let mut shown_now = notification("a", None);
        shown_now.id = NotificationId(2);
        shown_now.banner = true;
        let state = NotificationsState {
            notifications: vec![shown_now.clone(), notification("b", None)],
            banners: vec![shown_now],
            ..NotificationsState::default()
        };
        let view = NotificationsView::project(&state, &images());
        assert_eq!(view.notifications.len(), 2);
        assert_eq!(view.banners.len(), 1);
        assert_eq!(view.banners[0].id, NotificationId(2));
        assert_eq!(view.banners[0], view.notifications[0]);
        assert!(!view.banners[0].leaving && !view.notifications[0].leaving);
    }

    #[test]
    fn a_leaving_banner_shows_in_its_place_even_when_dismissed() {
        let mut current = notification("a", None);
        current.id = NotificationId(3);
        current.banner = true;
        let mut leaving = notification("a", None);
        leaving.id = NotificationId(2);
        leaving.leaving = true;
        let state = NotificationsState {
            notifications: vec![current.clone()],
            banners: vec![current, leaving],
            ..NotificationsState::default()
        };
        let view = NotificationsView::project(&state, &images());
        assert_eq!(view.notifications.len(), 1);
        let banners: Vec<_> = view
            .banners
            .iter()
            .map(|row| (row.id, row.banner, row.leaving))
            .collect();
        assert_eq!(
            banners,
            [
                (NotificationId(3), true, false),
                (NotificationId(2), false, true)
            ]
        );
    }

    #[test]
    fn a_lease_ends_at_its_instant() {
        let state = NotificationsState {
            do_not_disturb_lease: Some(Held {
                ends_at: Some(UNIX_EPOCH + Duration::from_millis(1_700_000_000_500)),
            }),
            ..NotificationsState::default()
        };
        let view = NotificationsView::project(&state.clone(), &images());
        assert!(view.do_not_disturb_leased);
        assert_eq!(view.do_not_disturb_lease_end, Some(1_700_000_000.5));
        let written = Properties::of(&global(), Some(&state));
        assert_eq!(
            written.get("has-do-not-disturb-lease-end"),
            Some(&Value::Bool(true))
        );
        let open = NotificationsState {
            do_not_disturb_lease: Some(Held { ends_at: None }),
            ..state
        };
        let view = NotificationsView::project(&open, &images());
        assert!(view.do_not_disturb_leased);
        assert_eq!(view.do_not_disturb_lease_end, None);
    }

    #[test]
    fn notifications_are_numbered_within_their_application() {
        let list = [
            notification("Mail", Some("mail")),
            notification("Chat", None),
            notification("Mail app", Some("mail")),
            notification("Chat", None),
            notification("", None),
            notification("Chat", Some("")),
        ];
        let places: Vec<(usize, usize)> = groups(&list)
            .into_iter()
            .map(|group| (group.index, group.size))
            .collect();
        assert_eq!(places, [(0, 2), (0, 3), (1, 2), (1, 3), (0, 1), (2, 3)]);
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Notifications::definition(), &dir)
            .unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn an_invoke_takes_the_token_of_its_window_and_the_others_take_none() {
        let invoke = Invoke::parse(
            &[Value::Number(3.0), Value::from("open")],
            Some("token-1".into()),
        )
        .unwrap();
        assert_eq!(invoke.notification_id, NotificationId(3));
        assert_eq!(invoke.action_id, "open");
        assert_eq!(invoke.token.as_deref(), Some("token-1"));
        assert_eq!(
            invoke.to_values(),
            [Value::Number(3.0), Value::from("open")],
            "the token isn't an argument"
        );
        let dismiss = global()
            .actions
            .iter()
            .any(|action| action.name == "dismiss" && !action.activates);
        assert!(dismiss);
    }

    fn shown(
        global: &GlobalDef,
        contexts: &Contexts,
        shown: &mut Shown,
        state: NotificationsState,
    ) {
        let state: std::sync::Arc<dyn std::any::Any + Send + Sync> = std::sync::Arc::new(state);
        global.show_with(Some(&state), shown, contexts, &mut |_, _| {});
    }

    #[test]
    fn a_picture_is_made_once_while_the_same_pixels_come_and_goes_with_its_notification() {
        let images = images();
        let mut state = NotificationsState {
            notifications: vec![full()],
            ..NotificationsState::default()
        };
        let first = NotificationsView::project(&state, &images).notifications[0]
            .image
            .clone();
        // another update that keeps the pixels' data
        state.notifications[0].summary = "changed".into();
        let again = NotificationsView::project(&state, &images).notifications[0]
            .image
            .clone();
        assert!(first.0.is_some());
        assert_eq!(again, first);

        let global = global();
        let contexts = global.contexts();
        let mut shown_state = Shown::default();
        shown(&global, &contexts, &mut shown_state, state);
        let cached = contexts.cache_stats();
        assert_eq!(
            (cached[0].name, cached[0].entries, cached[0].bytes),
            ("notifications (images)", 1, Some(4))
        );
        shown(
            &global,
            &contexts,
            &mut shown_state,
            NotificationsState::default(),
        );
        let cached = contexts.cache_stats();
        assert_eq!((cached[0].entries, cached[0].bytes), (0, Some(0)));
    }

    #[test]
    fn the_time_of_a_notification_before_the_epoch_is_0() {
        let mut early = notification("a", None);
        early.timestamp = SystemTime::UNIX_EPOCH - Duration::from_secs(5);
        let state = NotificationsState {
            notifications: vec![early],
            ..NotificationsState::default()
        };
        assert_eq!(
            NotificationsView::project(&state, &images()).notifications[0].time,
            0.0
        );
    }

    #[test]
    fn the_server_shows_10_banners_unless_set() {
        assert_eq!(NotificationServer::default().max_banners, 10);
    }

    #[test]
    fn a_server_without_limit_joins_with_a_default_server_at_the_limit() {
        let unlimited = NotificationServer {
            max_banners: 0,
            ..NotificationServer::default()
        };
        let joined = unlimited.clone().join(NotificationServer::default());
        assert_eq!(joined.max_banners, 10);
        assert_eq!(
            NotificationServer::default().join(unlimited).max_banners,
            10
        );
    }
}
