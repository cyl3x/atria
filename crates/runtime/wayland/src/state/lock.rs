use super::{PopupsToClose, Role, State, Surface, WindowRef, sctk_keyboard, tell};
use crate::{
    keys::LockKeyboard,
    platform::{LockScreen, LockState},
    scale::valid_scale,
    window::LayerWindow,
};
use smithay_client_toolkit::{
    session_lock::{
        SessionLock, SessionLockHandler, SessionLockSurface, SessionLockSurfaceConfigure,
    },
    shell::WaylandSurface,
};
use std::{
    rc::Weak,
    time::{Duration, Instant},
};
use wayland_client::{Connection, QueueHandle, protocol::wl_surface::WlSurface};

/// How many times a lock makes a lock surface again to take the keyboard back from another client
/// before it leaves the warning to the config: a client that grabs on every map would otherwise
/// keep this loop going.
const MAX_KEYBOARD_RETAKES: u8 = 3;

/// The wait before a lock surface whose drawing target couldn't be made is made again: doubling
/// from 100 ms to 2 s, for as long as the lock lasts, since a lock window that never draws leaves
/// the session locked with no way to type the password.
pub(super) fn lock_retry_delay(failures: u32) -> Duration {
    Duration::from_millis(100)
        .saturating_mul(1_u32.checked_shl(failures.min(5)).unwrap_or(32))
        .min(Duration::from_secs(2))
}

/// A lock surface that couldn't get its drawing target and is made again at `at`.
#[derive(Debug, Clone, Copy)]
pub(super) struct LockRetry {
    pub(super) at: Instant,
    pub(super) failures: u32,
}

/// Hyprland refuses a lock after the locking client died, unless this option is set.
const HYPRLAND_RESTORE_OPTION: &str = "misc:allow_session_lock_restore";

fn refusal_message(on_hyprland: bool) -> String {
    if on_hyprland {
        format!(
            "the compositor refused to lock the session; after a crashed lock Hyprland needs {HYPRLAND_RESTORE_OPTION} = true"
        )
    } else {
        "the compositor refused to lock the session".to_owned()
    }
}

/// A window's lock surface. Dropping it destroys the protocol object and its `wl_surface`.
pub(super) struct LockRole {
    pub(super) surface: SessionLockSurface,
}

/// Whether a window gets no keys and no pointer input: the session is `locking` and it isn't a
/// lock window. A key, a press, a release or a scroll is dropped, and entering or moving over it
/// is leaving.
pub(super) fn input_barred(locking: bool, lock_window: bool) -> bool {
    locking && !lock_window
}

impl SessionLockHandler for State {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        tracing::info!("the compositor locked the session");
        if self.unlock_when_locked {
            self.release_lock();
        } else {
            self.set_lock_state(LockState::Locked);
        }
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, lock: SessionLock) {
        // after `locked`, the protocol wants unlock_and_destroy; before it, destroy, which
        // dropping the lock does
        let held = lock.is_locked();
        if held {
            lock.unlock();
            tracing::warn!("the compositor ended the session lock");
        } else {
            tracing::warn!(
                "{}",
                refusal_message(std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some())
            );
        }
        self.end_lock(if held {
            LockState::Unlocked
        } else {
            LockState::Refused
        });
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        lock_surface: SessionLockSurface,
        configure: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        self.configured(
            |surface| surface.is(lock_surface.wl_surface()),
            |_| Some((configure.new_size.0.max(1), configure.new_size.1.max(1))),
        );
    }
}

impl State {
    pub(crate) fn has_session_lock(&self) -> bool {
        self.session_lock_supported
    }

    /// Asks the compositor for the lock, and makes the lock surfaces of the lock windows shown.
    pub(super) fn start_lock(&mut self) {
        if self.session_lock.is_some() {
            return;
        }
        // no drop reaches a window once the lock is asked for
        self.drag_end(true);
        self.abort_drag_out();
        // a grabbing popup keeps the keyboard whatever focus changes, so the lock's keys would
        // go to it
        self.close_popups(&PopupsToClose::All);
        self.cancel_touches_outside_the_lock();
        // the held key's window gets no keys from now on
        self.repeat.stop();
        match self.session_lock_manager.lock(&self.qh) {
            Ok(lock) => {
                tracing::info!("asking the compositor to lock the session");
                self.session_lock = Some(lock);
                self.unlock_when_locked = false;
                self.keyboard_retakes = 0;
                self.set_lock_state(LockState::Locking);
                self.update_pointer_over();
                // committed before the lock surfaces take input (`attach_lock_surfaces` follows)
                self.place_keyboards();
                self.attach_lock_surfaces();
            }
            Err(error) => {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "the compositor can't lock the session"
                );
                self.set_lock_state(LockState::Refused);
            }
        }
    }

    /// Unlocks the session if the compositor confirmed the lock, after it is confirmed otherwise.
    pub(super) fn unlock(&mut self) {
        match self.shared.lock.get() {
            LockState::Locked => self.release_lock(),
            LockState::Locking => self.unlock_when_locked = true,
            LockState::Unlocked | LockState::Refused => {}
        }
    }

    /// Sends `unlock_and_destroy` for the confirmed lock and takes the lock surfaces down.
    fn release_lock(&mut self) {
        if let Some(lock) = &self.session_lock {
            lock.unlock();
        }
        self.end_lock(LockState::Unlocked);
    }

    /// The lock is over: its surfaces go, and `state` says whether it was held.
    fn end_lock(&mut self, state: LockState) {
        // the protocol has the surfaces destroyed after the lock object, and the compositor
        // shows a solid colour for one destroyed before it
        while let Some(index) = self.surfaces.iter().position(Surface::is_lock) {
            let window = self
                .surfaces
                .get(index)
                .map(|surface| Weak::clone(&surface.window));
            self.remove(index);
            // a lock window that had the keyboard would stay active, and `keyboard-focused`
            if let Some(window) = window {
                tell(self.focus.hide(&WindowRef(window)));
            }
        }
        self.lock_retry = None;
        self.session_lock = None;
        self.unlock_when_locked = false;
        self.lock_keyboard = LockKeyboard::default();
        self.set_lock_screen(LockScreen::default());
        self.set_lock_state(state);
        self.place_keyboards();
    }

    /// Whether this client holds the session lock or is taking it.
    pub(super) fn locking(&self) -> bool {
        self.shared.lock.get().is_held()
    }

    /// Moves every layer surface to the keyboard interactivity it has now (`keyboard_while`), after
    /// the lock state changed.
    fn place_keyboards(&mut self) {
        let locking = self.locking();
        for surface in &mut self.surfaces {
            let Role::Layer(role) = &mut surface.role else {
                continue;
            };
            role.touch_keyboard &= !locking;
            role.layer
                .set_keyboard_interactivity(sctk_keyboard(role.keyboard(locking)));
            role.layer.commit();
        }
    }

    pub(super) fn set_keyboard_elsewhere(&self, elsewhere: bool) {
        let screen = self.shared.lock_screen.get();
        if screen.keyboard_elsewhere != elsewhere {
            tracing::debug!(elsewhere, "keyboard elsewhere");
            self.set_lock_screen(LockScreen {
                keyboard_elsewhere: elsewhere,
                ..screen
            });
        }
    }

    fn set_lock_screen(&self, screen: LockScreen) {
        self.shared.lock_screen.set(screen);
        self.shared.lock_screen_changed.set(true);
    }

    /// Tells that the lock screen is on screen once every lock window has committed a frame to
    /// its lock surface: the windows being shown, each with a surface.
    pub(super) fn check_lock_presented(&self) {
        let screen = self.shared.lock_screen.get();
        if screen.presented || !self.locking() || self.lock_windows.is_empty() {
            return;
        }
        let all = self.lock_windows.iter().all(|weak| {
            weak.upgrade().is_some_and(|window| window.has_presented())
                && self
                    .surfaces
                    .iter()
                    .any(|surface| surface.is_lock() && surface.shows(weak))
        });
        if all {
            self.set_lock_screen(LockScreen {
                presented: true,
                ..screen
            });
        }
    }

    /// The keyboard left a lock surface and nothing of this platform has it: sway gave it to
    /// another client's layer surface or Xwayland window that mapped during the lock. Says so, and
    /// makes the lock surface again, which sway gives the keyboard when it maps; a client that
    /// takes it back every time wins after `MAX_KEYBOARD_RETAKES` lock surfaces, and the warning
    /// stays.
    pub(super) fn lost_lock_keyboard(&mut self, weak: &Weak<LayerWindow>) {
        let Some(index) = self
            .surfaces
            .iter()
            .position(|surface| surface.is_lock() && surface.shows(weak))
        else {
            // gone with its output
            return;
        };
        // the lock surface outlived its output by a dispatch: the keyboard left with it, and no
        // other client has taken it
        let output_known = self
            .surfaces
            .get(index)
            .and_then(|surface| surface.window.upgrade())
            .and_then(|window| window.lock_output())
            .is_some_and(|name| self.output_named(&name).is_some());
        if !output_known {
            return;
        }
        self.set_keyboard_elsewhere(true);
        let retakes = self.keyboard_retakes;
        if retakes >= MAX_KEYBOARD_RETAKES {
            tracing::warn!(
                retakes,
                "another client has the keyboard during the lock, and taking it back didn't last"
            );
            return;
        }
        tracing::warn!(
            retakes,
            "another client has the keyboard during the lock: making the lock surface again"
        );
        self.keyboard_retakes = retakes.saturating_add(1);
        self.remove(index);
        self.attach_lock_surfaces();
    }

    fn set_lock_state(&self, state: LockState) {
        if self.shared.lock.replace(state) != state {
            tracing::debug!(?state, "session lock");
            self.shared.lock_changed.set(true);
        }
    }

    /// Makes the lock surface of every shown lock window that has none, while a lock is held or
    /// asked for. A window whose output isn't known yet waits for it.
    pub(super) fn attach_lock_surfaces(&mut self) {
        let Some(lock) = self.session_lock.clone() else {
            return;
        };
        for weak in self.lock_windows.clone() {
            if self.surfaces.iter().any(|surface| surface.shows(&weak)) {
                continue;
            }
            self.create_lock_surface(&lock, &weak);
        }
    }

    fn create_lock_surface(&mut self, lock: &SessionLock, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(name) = window.lock_output() else {
            return;
        };
        let Some(output) = self.output_named(&name) else {
            return;
        };
        // a second lock surface on one output is a protocol error
        let taken = self.surfaces.iter().any(|surface| {
            surface.is_lock()
                && surface
                    .window
                    .upgrade()
                    .is_some_and(|other| other.lock_output().as_deref() == Some(name.as_str()))
        });
        if taken {
            tracing::warn!(
                output = name,
                "a second lock window for an output, left out"
            );
            return;
        }
        let scale = self
            .outputs
            .info(&output)
            .and_then(|info| valid_scale(f64::from(info.scale_factor)))
            .unwrap_or(1.0);
        let surface = self.compositor.create_surface(&self.qh);
        let (fractional, viewport) = self.scaling(&surface);
        let surface = lock.create_lock_surface(surface, &output, &self.qh);
        tracing::debug!(output = name, "lock surface created");
        self.surfaces.push(Surface {
            window: Weak::clone(weak),
            role: Role::Lock(LockRole { surface }),
            fractional,
            viewport,
            size: (1, 1),
            scale,
            configured: false,
            mapped: false,
            frame_pending: false,
            entered: Vec::new(),
            followed: None,
            blur: None,
        });
    }

    /// How long until a lock surface that failed is made again, if one waits.
    pub(crate) fn lock_retry_in(&self) -> Option<Duration> {
        self.lock_retry
            .map(|retry| retry.at.saturating_duration_since(Instant::now()))
    }

    /// Tells the lock's watchers that input reached `window`, when it is a lock window of a lock
    /// that is held.
    pub(super) fn note_lock_activity(&self, window: &LayerWindow) {
        if window.is_lock_window() && self.locking() {
            self.shared.note_lock_activity();
        }
    }

    pub(super) fn is_lock_surface(&self, surface: &WlSurface) -> bool {
        self.surfaces
            .iter()
            .any(|other| other.is_lock() && other.is(surface))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_on_hyprland_names_the_option_that_allows_a_relock() {
        assert!(refusal_message(true).contains("misc:allow_session_lock_restore"));
        assert!(!refusal_message(false).contains("misc:"));
    }

    #[test]
    fn a_failed_lock_surface_is_retried_quickly_at_first_and_every_two_seconds_at_most() {
        let delays: Vec<u128> = [0, 1, 2, 3, 4, 5, 6, 100, u32::MAX]
            .map(|failures| lock_retry_delay(failures).as_millis())
            .into();
        assert_eq!(delays, [100, 200, 400, 800, 1600, 2000, 2000, 2000, 2000]);
    }

    #[test]
    fn only_a_lock_window_gets_input_while_the_session_is_locked() {
        assert!(input_barred(true, false));
        assert!(!input_barred(true, true));
        assert!(!input_barred(false, false));
        assert!(!input_barred(false, true));
    }
}
