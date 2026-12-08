//! The UI thread's side of [`Ui`], the capability a service reaches the platform through: its
//! requests travel the runtime's command queue and run against [`Platform`] here, over the
//! Wayland platform and the config's windows.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::rc::Rc;

use atria_core::ui::{LockScreen, LockState, Platform, Presented, Ui};
use atria_framework::{ShellWindow, Surfaces};
use atria_ipc as ipc;
use atria_wayland::{Handle, Presentation};

use crate::bridge::Window;
use crate::commands::{self, Command, Commands};
use crate::watchdog::Watchdog;

/// The capability whose requests reach the UI thread through `commands`.
pub(crate) fn capability(commands: &Commands) -> Ui {
    let commands = commands.clone();
    Ui::new(move |job| commands.send(Command::Ui(job)))
}

/// The platform as the runtime has it while it handles a request.
pub(crate) struct Runtime<'a> {
    pub(crate) handle: &'a Handle,
    pub(crate) surfaces: &'a Surfaces,
    pub(crate) commands: &'a Commands,
    pub(crate) watchdog: &'a Rc<Watchdog>,
}

impl Platform for Runtime<'_> {
    fn lock_supported(&self) -> bool {
        self.handle.lock_supported()
    }

    fn lock_session(&self) -> Result<(), String> {
        self.handle
            .lock_session()
            .map_err(|error| atria_core::error_chain(&error))
    }

    fn unlock_session(&self) {
        self.handle.unlock_session();
    }

    fn watch_lock(&self, mut report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {
        let mut convert = move |state| {
            report(match state {
                atria_wayland::LockState::Unlocked => LockState::Unlocked,
                atria_wayland::LockState::Locking => LockState::Locking,
                atria_wayland::LockState::Locked => LockState::Locked,
                atria_wayland::LockState::Refused => LockState::Refused,
            })
        };
        if convert(self.handle.lock_state()).is_break() {
            return;
        }
        self.handle.watch_lock(convert);
    }

    fn watch_lock_screen(&self, mut report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {
        self.handle.watch_lock_screen(move |screen| {
            report(LockScreen {
                keyboard_elsewhere: screen.keyboard_elsewhere,
                presented: screen.presented,
            })
        });
    }

    fn watch_lock_activity(&self, report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {
        self.handle.watch_lock_activity(report);
    }

    fn watchdog_while_locked(&self) {
        self.watchdog.follow_lock(self.handle);
    }

    fn set_lock_window_kind(&self, present: bool) {
        self.handle.set_lock_window_kind(present);
    }

    fn request(&self, line: &str) -> Result<(), String> {
        let request = commands::binding(line)?;
        self.commands.send(Command::Request(request));
        Ok(())
    }

    fn after_presented(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        let windows = presenting(self.surfaces.windows(), |window| window.shows(global));
        self.after_frames(&windows, done, Handle::after_presented);
    }

    fn after_answers_presented(
        &self,
        global: &'static str,
        done: Box<dyn FnOnce(Presented) + Send>,
    ) {
        let windows = presenting(self.surfaces.windows(), |window| {
            window.counts_calls(global)
        });
        self.after_frames(&windows, done, Handle::after_presented);
    }

    fn after_answers_drawn(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        let windows = presenting(self.surfaces.windows(), |window| {
            window.counts_calls(global)
        });
        self.after_frames(&windows, done, Handle::after_committed);
    }

    fn quit(&self) {
        self.commands.send(Command::Request(ipc::Request::Quit));
    }

    fn runtime_dir(&self) -> Option<PathBuf> {
        atria_core::runtime_dir::display_dir_from_env()
    }
}

impl Runtime<'_> {
    /// Calls `done` once each of `windows` has had a frame drawn from now on followed by `follow`:
    /// presented or committed.
    fn after_frames(
        &self,
        windows: &[&dyn ShellWindow],
        done: Box<dyn FnOnce(Presented) + Send>,
        follow: fn(&Handle, &slint::Window, Hook) -> Result<(), atria_wayland::Error>,
    ) {
        if windows.is_empty() {
            done(Presented::NotShown);
            return;
        }
        let waiting = Rc::new(RefCell::new(Waiting {
            left: windows.len(),
            discarded: false,
            done: Some(done),
        }));
        for window in windows {
            let hook = Rc::clone(&waiting);
            let hooked = follow(
                self.handle,
                window.window(),
                Box::new(move |presentation| {
                    hook.borrow_mut()
                        .one(presentation == Presentation::Discarded);
                }),
            );
            if hooked.is_err() {
                waiting.borrow_mut().one(true);
            }
        }
    }
}

/// The windows of the runtime's own among `windows` that `waits` for.
pub(crate) fn presenting<'a>(
    windows: impl Iterator<Item = &'a dyn ShellWindow>,
    waits: impl Fn(&Window) -> bool,
) -> Vec<&'a dyn ShellWindow> {
    windows
        .filter(|window| window.as_any().downcast_ref::<Window>().is_some_and(&waits))
        .collect()
}

type Hook = Box<dyn FnOnce(Presentation)>;

/// The windows [`Platform::after_presented`] waits for, and what waits.
struct Waiting {
    left: usize,
    discarded: bool,
    done: Option<Box<dyn FnOnce(Presented) + Send>>,
}

impl Waiting {
    fn one(&mut self, discarded: bool) {
        self.discarded |= discarded;
        self.left = self.left.saturating_sub(1);
        if self.left == 0
            && let Some(done) = self.done.take()
        {
            done(if self.discarded {
                Presented::Discarded
            } else {
                Presented::Presented
            });
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        // a window that goes, as a reload drops it, drops its hooks unrun
        if let Some(done) = self.done.take() {
            done(Presented::Discarded);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A wait for `windows` windows, and what it answered.
    fn waiting(windows: usize) -> (Waiting, Arc<Mutex<Vec<Presented>>>) {
        let answers = Arc::new(Mutex::new(Vec::new()));
        let answered = Arc::clone(&answers);
        let waiting = Waiting {
            left: windows,
            discarded: false,
            done: Some(Box::new(move |presented| {
                answered.lock().unwrap().push(presented);
            })),
        };
        (waiting, answers)
    }

    #[test]
    fn a_wait_whose_windows_go_unpresented_answers_discarded() {
        let (mut wait, answers) = waiting(2);
        wait.one(false);
        drop(wait);
        assert_eq!(*answers.lock().unwrap(), [Presented::Discarded]);
    }

    #[test]
    fn a_wait_answers_once() {
        let (mut wait, answers) = waiting(2);
        wait.one(false);
        wait.one(false);
        drop(wait);
        assert_eq!(*answers.lock().unwrap(), [Presented::Presented]);
    }
}
