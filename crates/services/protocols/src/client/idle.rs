use super::Client;
use std::collections::BTreeSet;
use std::time::Duration;

use tracing::warn;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    self, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1;

use crate::state::{IdleState, IdleTimeout};

#[derive(Default)]
pub(super) struct LiveIdle {
    notifier: Option<ExtIdleNotifierV1>,
    notifications: Vec<(Duration, ExtIdleNotificationV1)>,
    idle: BTreeSet<Duration>,
}

impl Client {
    /// Brings the notifications in line with `wanted`: one per timeout.
    pub(super) fn watch_idle(&mut self, wanted: &BTreeSet<Duration>) {
        if wanted.is_empty() {
            if let Some(live) = self.idle.take() {
                for (_, notification) in live.notifications {
                    notification.destroy();
                }
                if let Some(notifier) = live.notifier {
                    notifier.destroy();
                }
                self.updates.idle = Some(IdleState::default());
            }
            return;
        }
        let live = self.idle.get_or_insert_with(|| LiveIdle {
            notifier: self.globals.bind(&self.qh, 1..=1, ()).ok(),
            ..LiveIdle::default()
        });
        live.notifications.retain(|(timeout, notification)| {
            let keep = wanted.contains(timeout);
            if !keep {
                notification.destroy();
                live.idle.remove(timeout);
            }
            keep
        });
        if let (Some(notifier), Some(seat)) = (&live.notifier, &self.seat) {
            for timeout in wanted {
                if live.notifications.iter().any(|(held, _)| held == timeout) {
                    continue;
                }
                let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
                let notification =
                    notifier.get_idle_notification(milliseconds, seat, &self.qh, *timeout);
                live.notifications.push((*timeout, notification));
            }
        }
        self.refresh_idle();
    }

    pub(super) fn refresh_idle(&mut self) {
        if let Some(live) = &self.idle {
            let mut timeouts: Vec<_> = live
                .notifications
                .iter()
                .map(|(timeout, _)| IdleTimeout {
                    timeout: *timeout,
                    idle: live.idle.contains(timeout),
                })
                .collect();
            timeouts.sort_by_key(|row| row.timeout);
            self.updates.idle = Some(IdleState {
                supported: Some(live.notifier.is_some() && self.seat.is_some()),
                timeouts,
            });
        }
    }
}

wayland_client::delegate_noop!(Client: ignore ExtIdleNotifierV1);

impl Dispatch<ExtIdleNotificationV1, Duration> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        timeout: &Duration,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.idle.count();
        let Some(live) = &mut state.idle else {
            return;
        };
        match event {
            ext_idle_notification_v1::Event::Idled => {
                live.idle.insert(*timeout);
            }
            ext_idle_notification_v1::Event::Resumed => {
                live.idle.remove(timeout);
            }
            _ => warn!("an idle event this version doesn't know"),
        }
        state.refresh_idle();
    }
}
