//! Holds: a call or an action counts its window until it is done.
//!
//! - **A call to a hidden window** holds every read of the window's uses ([`Held::All`]) and waits
//!   until each service whose demand that changed has delivered, up to [`CALL_BOUND`]: a handler
//!   reads what no binding of a hidden window has evaluated, so nothing counted it.
//! - **An action** holds what its window counted ([`Held::Keep`]) until the service is quiet, up
//!   to [`ACTION_BOUND`], so a window that hides at once still hears what the action brings.
//!
//! On a timeout the work goes on with what the service has, and a `warn!` names the service.
//! Nothing here runs at rest: a hold exists between a call and its handler's return, or an action
//! and its service going quiet, and its timer ends with it.

use std::cell::Cell;
use std::pin::{Pin, pin};
use std::rc::{Rc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use i_slint_core::properties::ChangeTracker;
use slint::{Timer, TimerMode};
use tokio::sync::oneshot;
use tracing::{debug, warn};

use super::demand::Held;
use super::live::Wait;
use super::{Services, Use};
use crate::commands::Command;

/// How long a call to a hidden window waits for a service to deliver.
pub(crate) const CALL_BOUND: Duration = Duration::from_millis(200);

/// How long an action keeps its window counting while its service works on it.
pub(crate) const ACTION_BOUND: Duration = Duration::from_secs(30);

/// Resolves after its duration, on Slint's timer: the UI thread has no tokio runtime to sleep on,
/// and dropping it ends the timer, so a wait that ended early leaves none behind.
pub(crate) struct After {
    _timer: Timer,
    elapsed: oneshot::Receiver<()>,
}

impl After {
    /// Resolves `bound` from now. UI thread only.
    pub(crate) fn new(bound: Duration) -> Self {
        let (tell, elapsed) = oneshot::channel();
        let timer = Timer::default();
        let mut tell = Some(tell);
        timer.start(TimerMode::SingleShot, bound, move || {
            if let Some(tell) = tell.take() {
                // the receiver is gone with the wait that ended early
                tell.send(()).unwrap_or_default();
            }
        });
        Self {
            _timer: timer,
            elapsed,
        }
    }
}

impl Future for After {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // a timer dropped unfired ends the sender, which is no reason to wait longer
        Pin::new(&mut self.elapsed).poll(cx).map(|_| ())
    }
}

/// What is held counting, until [`Services::release`].
pub(crate) struct Hold {
    held: Held,
    uses: Vec<Weak<Use>>,
    services: Vec<usize>,
    /// What each service whose demand the hold changed delivers.
    pub(crate) waits: Vec<(usize, &'static str, Wait)>,
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hold")
            .field("held", &self.held)
            .field("services", &self.services)
            .finish_non_exhaustive()
    }
}

impl Hold {
    /// Waits for what the services whose demand the hold changed deliver, up to `bound`, and
    /// returns the services to show the latest of. The services that didn't deliver in time are
    /// named in a warning: the work goes on with the data as it is.
    pub(crate) async fn delivered(&mut self, bound: Duration) -> Vec<usize> {
        let waits = std::mem::take(&mut self.waits);
        let served: Vec<usize> = waits.iter().map(|(service, ..)| *service).collect();
        let mut deadline = pin!(After::new(bound));
        let mut late: Vec<&'static str> = Vec::new();
        for (_, name, wait) in waits {
            if !late.is_empty() {
                late.push(name);
                continue;
            }
            let mut wait = wait;
            tokio::select! {
                () = &mut wait => {}
                () = &mut deadline => late.push(name),
            }
        }
        if !late.is_empty() {
            tracing::info!(
                target: "atria_test",
                event = "hold_timed_out",
                reason = "delivery",
                services = late.join(","),
            );
            warn!(
                services = ?late,
                bound_ms = u64::try_from(bound.as_millis()).unwrap_or(u64::MAX),
                "a service didn't deliver in time: the call runs with what it has"
            );
        }
        served
    }
}

impl Services {
    /// Holds `uses` counting while their windows don't. [`Held::All`] sends each service the
    /// demand the held uses make and sets up what to wait for: [`Hold::delivered`].
    pub(crate) fn hold(&self, uses: &[Rc<Use>], held: Held) -> Hold {
        let mut services = Vec::new();
        for usage in uses {
            usage.hold(held);
            if !services.contains(&usage.service) {
                services.push(usage.service);
            }
        }
        let mut waits = Vec::new();
        if held == Held::All {
            for &service in &services {
                if !self.recompute(service) {
                    continue;
                }
                if let Some((name, wait)) = self.delivery(service) {
                    waits.push((service, name, wait));
                }
            }
        }
        tracing::info!(
            target: "atria_test",
            event = "hold_started",
            held = ?held,
            services = services.iter().map(|&service| self.name(service)).collect::<Vec<_>>().join(","),
        );
        Hold {
            held,
            uses: uses.iter().map(Rc::downgrade).collect(),
            services,
            waits,
        }
    }

    /// Ends `hold`: what it kept counting goes with the windows that don't count, and the services
    /// hear the demand that is left.
    pub(crate) fn release(&self, hold: Hold) {
        for usage in hold.uses.iter().filter_map(Weak::upgrade) {
            usage.release(hold.held);
        }
        tracing::info!(
            target: "atria_test",
            event = "hold_ended",
            held = ?hold.held,
            services = hold.services.iter().map(|&service| self.name(service)).collect::<Vec<_>>().join(","),
        );
        // also for a window that went meanwhile: its demand leaves with it
        self.recompute_all(hold.services);
    }

    /// Ends `hold` after the commands queued so far have been handled: a handler that showed its
    /// window finds it counting then, and the demand doesn't drop and start again.
    pub(crate) fn release_after_commands(&self, hold: Hold) {
        let id = self.0.releases.get().wrapping_add(1);
        self.0.releases.set(id);
        self.0.releasing.borrow_mut().insert(id, hold);
        self.0.commands.send(Command::Release(id));
    }

    /// Handles [`Command::Release`].
    pub(crate) fn released(&self, id: u64) {
        let hold = self.0.releasing.borrow_mut().remove(&id);
        if let Some(hold) = hold {
            self.release(hold);
        }
    }

    /// Shows the latest snapshot of each service in `served`, which a hold waited for.
    pub(crate) fn show_latest(&self, served: &[usize]) {
        for &service in served {
            self.apply(service);
        }
    }

    /// Ends `hold` once the service at `service` is `quiet`, or after [`ACTION_BOUND`].
    pub(crate) fn release_when_quiet(&self, hold: Hold, service: usize, quiet: Wait) {
        let inner = Rc::downgrade(&self.0);
        let name = self.name(service);
        let kept = Rc::new(Cell::new(Some(hold)));
        let task = {
            let kept = Rc::clone(&kept);
            async move {
                let mut quiet = quiet;
                let mut deadline = pin!(After::new(ACTION_BOUND));
                tokio::select! {
                    () = &mut quiet => debug!(service = name, "an action's hold ended"),
                    () = &mut deadline => {
                        tracing::info!(
                            target: "atria_test",
                            event = "hold_timed_out",
                            reason = "quiet",
                            services = name,
                        );
                        warn!(
                            service = name,
                            "an action's service didn't go quiet in time: its window stops counting"
                        );
                    }
                }
                if let (Some(inner), Some(hold)) = (inner.upgrade(), kept.take()) {
                    let services = Self(inner);
                    // quiet can come before the snapshot it follows: what the action brought is
                    // shown first, and what that sets off, such as a chain's next action with a
                    // hold of its own, runs before this hold ends
                    services.apply(service);
                    ChangeTracker::run_change_handlers();
                    services.release(hold);
                }
            }
        };
        // without an event loop the hold ends with the action
        if let Err(error) = slint::spawn_local(task) {
            debug!(
                error = &error as &dyn std::error::Error,
                "no event loop to keep an action's window counting"
            );
            if let Some(hold) = kept.take() {
                self.release(hold);
            }
        }
    }
}
