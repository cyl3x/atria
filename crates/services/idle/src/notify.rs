//! The compositor's idle notifications, `ext-idle-notify-v1`: one notification per timeout a
//! binding asks about, on a connection of the service's own that reads on the services runtime.
//!
//! The connection is made at the start and reads only the registry, to know whether the protocol
//! is there; the notifier and the seat are bound while a timeout is asked about. The compositor
//! counts idle only while nothing inhibits it (a window's `inhibit-idle`, a video playing through
//! `zwp_idle_inhibit_manager_v1`).

use std::collections::BTreeSet;
use std::path::Path;
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::PollNext;
use atria_protocols::Link;
use tracing::warn;
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    self, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

use crate::Error;

/// The dispatch state: which timeouts the compositor called idle.
#[derive(Debug, Default)]
struct Idled {
    idle: BTreeSet<Duration>,
}

/// What is bound while a timeout is asked about.
struct Bound {
    notifier: ExtIdleNotifierV1,
    notifications: Vec<(Duration, ExtIdleNotificationV1)>,
}

/// The connection and what is bound on it.
pub(crate) struct Notifier {
    link: Link,
    queue: EventQueue<Idled>,
    handle: QueueHandle<Idled>,
    globals: GlobalList,
    idled: Idled,
    /// Bound once and kept: a seat bound at version 1 has no request to let it go.
    seat: Option<WlSeat>,
    bound: Option<Bound>,
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier")
            .field("bound", &self.bound.is_some())
            .finish_non_exhaustive()
    }
}

impl PollNext for Notifier {
    type Item = Result<(), Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll(cx).map(Some)
    }
}

impl Notifier {
    /// Connects to the compositor at `socket` and reads its globals; the round trip runs on the
    /// blocking pool, since it waits for the compositor.
    pub(crate) async fn connect(socket: &Path) -> Result<Self, Error> {
        let (link, globals, queue) = Link::connect::<Idled>(socket).await.map_err(compositor)?;
        Ok(Self {
            handle: queue.handle(),
            link,
            queue,
            globals,
            idled: Idled::default(),
            seat: None,
            bound: None,
        })
    }

    /// Whether the compositor advertises the notifier and a seat, as the registry says now.
    pub(crate) fn supported(&self) -> bool {
        self.globals.contents().with_list(|list| {
            let has = |interface: &str| {
                list.iter()
                    .any(|global| global.interface == interface && global.version >= 1)
            };
            has("wl_seat") && has("ext_idle_notifier_v1")
        })
    }

    /// The timeouts the compositor called idle and hasn't said the user is back from.
    pub(crate) fn idle(&self) -> &BTreeSet<Duration> {
        &self.idled.idle
    }

    /// Brings the notifications in line with `wanted`: one per timeout, none when it is empty.
    pub(crate) fn watch(&mut self, wanted: &BTreeSet<Duration>) -> Result<(), Error> {
        if wanted.is_empty() {
            self.release();
            return Ok(());
        }
        if self.bound.is_none() && self.supported() {
            if self.seat.is_none() {
                self.seat = self.globals.bind(&self.handle, 1..=1, ()).ok();
            }
            let notifier = self.globals.bind(&self.handle, 1..=1, ()).ok();
            if let (Some(notifier), Some(_)) = (notifier, &self.seat) {
                self.bound = Some(Bound {
                    notifier,
                    notifications: Vec::new(),
                });
            } else {
                warn!("the compositor's idle notifier or seat can't be bound");
            }
        }
        if let (Some(bound), Some(seat)) = (&mut self.bound, &self.seat) {
            let idle = &mut self.idled.idle;
            bound.notifications.retain(|(timeout, notification)| {
                let keep = wanted.contains(timeout);
                if !keep {
                    notification.destroy();
                    idle.remove(timeout);
                }
                keep
            });
            for timeout in wanted {
                if bound.notifications.iter().any(|(held, _)| held == timeout) {
                    continue;
                }
                let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
                let notification = bound.notifier.get_idle_notification(
                    milliseconds,
                    seat,
                    &self.handle,
                    *timeout,
                );
                bound.notifications.push((*timeout, notification));
            }
        }
        self.flush()
    }

    /// Destroys every notification and the notifier.
    pub(crate) fn release(&mut self) {
        if let Some(bound) = self.bound.take() {
            for (_, notification) in bound.notifications {
                notification.destroy();
            }
            bound.notifier.destroy();
        }
        self.idled.idle.clear();
        if let Err(error) = self.flush() {
            warn!(?error, "sending the release of the idle notifier");
        }
    }

    /// Reads what the compositor has sent and handles it: ready when the connection had news.
    /// `Pending` keeps the waker with the socket.
    pub(crate) fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        match self.link.poll_read(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => return Poll::Ready(Err(compositor(error))),
            Poll::Pending => return Poll::Pending,
        }
        let dispatched = self
            .queue
            .dispatch_pending(&mut self.idled)
            .map(|_handled| ())
            .map_err(compositor);
        Poll::Ready(dispatched.and_then(|()| self.flush()))
    }

    fn flush(&self) -> Result<(), Error> {
        self.link.flush().map_err(compositor)
    }
}

fn compositor(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Compositor(Box::new(error))
}

impl Dispatch<WlRegistry, GlobalListContents> for Idled {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(Idled: ignore WlSeat);
wayland_client::delegate_noop!(Idled: ignore ExtIdleNotifierV1);

impl Dispatch<ExtIdleNotificationV1, Duration> for Idled {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        timeout: &Duration,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => {
                state.idle.insert(*timeout);
            }
            ext_idle_notification_v1::Event::Resumed => {
                state.idle.remove(timeout);
            }
            _ => warn!("an idle event this version doesn't know"),
        }
    }
}
