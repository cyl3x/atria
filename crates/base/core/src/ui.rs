//! What a service asks of the UI thread's platform, the compositor connection the windows live on:
//! [`Ui`], a capability the runtime makes and a service's config carries. A request runs on the UI
//! thread, which owns the platform, and its answer comes back to the service as a value it awaits
//! on a task of its own ([`Ctx::spawn`](crate::actor::Ctx::spawn)), so it arrives as a message.
//! A test gives the service a [`Ui`] over a fake [`Platform`].

use std::fmt;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::oneshot;

/// What the UI thread's platform does for services. The runtime implements it over the Wayland
/// platform; every method runs on the UI thread and must not block.
pub trait Platform {
    /// Whether the compositor offers a session lock (`ext-session-lock-v1`).
    fn lock_supported(&self) -> bool;

    /// Asks the compositor to lock the session; the lock windows show once it does, and
    /// [`watch_lock`](Self::watch_lock) reports the states it goes through.
    ///
    /// # Errors
    ///
    /// Why the lock can't be asked for, in a few words: no protocol, no lock window, or a lock
    /// already held.
    fn lock_session(&self) -> Result<(), String>;

    /// Ends this shell's lock of the session.
    fn unlock_session(&self);

    /// Calls `report` on the UI thread with the current state of the lock at once, then with
    /// every state it goes through.
    ///
    /// It stops when `report` returns [`ControlFlow::Break`]: a watch of a run that ended breaks
    /// at the next report, as the channel it reports into is closed, and is dropped then.
    fn watch_lock(&self, report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>);

    /// Calls `report` on the UI thread with every change of what the lock windows have of the
    /// keyboard and the screen ([`LockScreen`]), from now on.
    ///
    /// It stops as [`watch_lock`](Self::watch_lock) does.
    fn watch_lock_screen(&self, report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>);

    /// Calls `report` on the UI thread when a key, pointer or touch event reaches a lock window
    /// while the session is locking or locked, at most twice a second, from now on.
    ///
    /// It stops as [`watch_lock`](Self::watch_lock) does.
    fn watch_lock_activity(&self, report: Box<dyn FnMut() -> ControlFlow<()> + Send>);

    /// From now on arms systemd's watchdog while the session is locking or locked, and disarms it
    /// after.
    ///
    /// A UI thread or services thread that hangs behind the lock gets the shell restarted, which
    /// locks again. Nothing happens outside systemd (no `NOTIFY_SOCKET`), and a second call adds
    /// nothing.
    fn watchdog_while_locked(&self);

    /// Tells the platform whether the config has a lock window, which decides whether a lock may
    /// start while no output shows one.
    fn set_lock_window_kind(&self, present: bool);

    /// Runs what follows `nop atria` in a compositor's keybinding, queued for the runtime.
    ///
    /// They are the words of an `atria msg` request (`toggle panel`, `call volume-up`).
    ///
    /// # Errors
    ///
    /// Why the words are no request.
    fn request(&self, line: &str) -> Result<(), String>;

    /// Calls `done` once every shown window whose definition references `global` has had a frame
    /// drawn from now on presented on an output.
    ///
    /// For a request a person must have seen before it is acted on, such as an authentication
    /// dialog. At once with [`Presented::NotShown`] when no such window is shown.
    fn after_presented(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>);

    /// Like [`after_presented`](Self::after_presented), counting only the shown windows that count
    /// a call of `global`: a query, a rate ask, or a function that reads its properties. For a
    /// service whose answers are what changes, such as a drawing's tiles.
    fn after_answers_presented(
        &self,
        global: &'static str,
        done: Box<dyn FnOnce(Presented) + Send>,
    ) {
        self.after_presented(global, done);
    }

    /// Like [`after_answers_presented`](Self::after_answers_presented), at the frames' commit.
    fn after_answers_drawn(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        self.after_answers_presented(global, done);
    }

    /// Asks the runtime to quit, as `atria msg quit` does: refused, and logged, while the session
    /// is locked.
    fn quit(&self);

    /// Where the shell on this display keeps its sockets and markers; `None` without
    /// `XDG_RUNTIME_DIR`.
    ///
    /// It is `$XDG_RUNTIME_DIR/atria/<display>/` ([`runtime_dir`](crate::runtime_dir)).
    fn runtime_dir(&self) -> Option<PathBuf>;
}

/// Where the session lock is, as [`Platform::watch_lock`] reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LockState {
    /// No lock of this shell's.
    #[default]
    Unlocked,
    /// Asked for; the compositor hasn't confirmed it yet.
    Locking,
    /// The compositor shows nothing but the lock windows.
    Locked,
    /// The compositor refused the lock, as it does while another client holds one.
    Refused,
}

/// What the lock windows have of the keyboard and the screen, as
/// [`Platform::watch_lock_screen`] reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockScreen {
    /// Another client has the keyboard: what is typed at the lock screen goes to it.
    pub keyboard_elsewhere: bool,
    /// Every lock window has drawn a frame since the lock began: what the compositor shows is the
    /// lock screen, not what was under it.
    pub presented: bool,
}

/// What became of the frames [`Platform::after_presented`] waited for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    /// Every window that shows the global presented one.
    Presented,
    /// A window's surface went before its frame was presented: ask again once it is shown.
    Discarded,
    /// No shown window references the global.
    NotShown,
}

/// A request for the UI thread.
pub type Job = Box<dyn FnOnce(&dyn Platform) + Send>;

/// The way to the UI thread's [`Platform`], for a service's config. Cheap to clone; any thread.
#[derive(Clone)]
pub struct Ui {
    send: Arc<dyn Fn(Job) + Send + Sync>,
}

impl fmt::Debug for Ui {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ui").finish_non_exhaustive()
    }
}

impl Ui {
    /// A capability whose requests `send` takes to the UI thread, where the runtime runs each
    /// with its platform; a test runs them on a fake one.
    pub fn new(send: impl Fn(Job) + Send + Sync + 'static) -> Self {
        Self {
            send: Arc::new(send),
        }
    }

    /// Runs `job` on the UI thread, without an answer.
    pub fn tell(&self, job: impl FnOnce(&dyn Platform) + Send + 'static) {
        (self.send)(Box::new(job));
    }

    /// Runs `line`, the words of an `atria msg` request, on the UI thread ([`Platform::request`]);
    /// one that is no request is logged. A compositor's backend sends what a keybinding says.
    pub fn request(&self, line: &str) {
        let line = line.to_owned();
        self.tell(move |platform| {
            if let Err(reason) = platform.request(&line) {
                tracing::warn!(line, reason, "a binding of the compositor isn't a request");
            }
        });
    }

    /// Runs `job` on the UI thread and resolves with what it returns; `None` when the UI thread
    /// dropped the request unrun, as it does while the shell stops.
    pub fn ask<R: Send + 'static>(
        &self,
        job: impl FnOnce(&dyn Platform) -> R + Send + 'static,
    ) -> impl Future<Output = Option<R>> + Send + 'static {
        let (answer, answered) = oneshot::channel();
        self.tell(move |platform| {
            // the asker may have stopped waiting
            let _gone = answer.send(job(platform));
        });
        async move { answered.await.ok() }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::PoisonError;

    use super::*;

    /// A platform that records what it was asked.
    #[derive(Default)]
    struct Fake {
        asked: Mutex<Vec<&'static str>>,
    }

    impl Fake {
        fn note(&self, what: &'static str) {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(what);
        }
    }

    impl Platform for Fake {
        fn lock_supported(&self) -> bool {
            true
        }

        fn lock_session(&self) -> Result<(), String> {
            self.note("lock");
            Ok(())
        }

        fn unlock_session(&self) {
            self.note("unlock");
        }

        fn watch_lock(&self, mut report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {
            self.note("watch");
            let _flow = report(LockState::Locked);
        }

        fn watch_lock_screen(
            &self,
            mut report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>,
        ) {
            self.note("screen");
            let _flow = report(LockScreen {
                keyboard_elsewhere: false,
                presented: true,
            });
        }

        fn watch_lock_activity(&self, mut report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {
            self.note("activity");
            let _flow = report();
        }

        fn watchdog_while_locked(&self) {
            self.note("watchdog");
        }

        fn set_lock_window_kind(&self, _present: bool) {
            self.note("kind");
        }

        fn request(&self, line: &str) -> Result<(), String> {
            Err(format!("not a request: `{line}`"))
        }

        fn after_presented(&self, _global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
            done(Presented::NotShown);
        }

        fn quit(&self) {
            self.note("quit");
        }

        fn runtime_dir(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/run/user/1000/atria/wayland-1"))
        }
    }

    #[tokio::test]
    async fn a_request_runs_on_the_platform_and_its_answer_comes_back() {
        let fake = Arc::new(Fake::default());
        let platform = Arc::clone(&fake);
        let ui = Ui::new(move |job| job(&*platform));
        assert_eq!(
            ui.ask(|platform| platform.lock_session()).await,
            Some(Ok(()))
        );
        let (seen, mut states) = tokio::sync::mpsc::unbounded_channel();
        ui.tell(move |platform| {
            platform.watch_lock(Box::new(move |state| {
                if seen.send(state).is_ok() {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }));
        });
        assert_eq!(states.recv().await, Some(LockState::Locked));
        assert_eq!(
            *fake.asked.lock().unwrap_or_else(PoisonError::into_inner),
            ["lock", "watch"]
        );
    }

    #[tokio::test]
    async fn the_lock_services_requests_reach_the_platform() {
        let fake = Arc::new(Fake::default());
        let platform = Arc::clone(&fake);
        let ui = Ui::new(move |job| job(&*platform));
        let (seen, mut screens) = tokio::sync::mpsc::unbounded_channel();
        let (touched, mut activity) = tokio::sync::mpsc::unbounded_channel();
        ui.tell(move |platform| {
            platform.watch_lock_screen(Box::new(move |screen| {
                let _gone = seen.send(screen);
                ControlFlow::Continue(())
            }));
            platform.watch_lock_activity(Box::new(move || {
                let _gone = touched.send(());
                ControlFlow::Continue(())
            }));
            platform.watchdog_while_locked();
            platform.quit();
        });
        assert_eq!(
            screens.recv().await,
            Some(LockScreen {
                keyboard_elsewhere: false,
                presented: true,
            })
        );
        assert_eq!(activity.recv().await, Some(()));
        assert_eq!(
            ui.ask(|platform| platform.runtime_dir()).await,
            Some(Some(PathBuf::from("/run/user/1000/atria/wayland-1")))
        );
        assert_eq!(
            *fake.asked.lock().unwrap_or_else(PoisonError::into_inner),
            ["screen", "activity", "watchdog", "quit"]
        );
    }

    #[tokio::test]
    async fn a_request_the_ui_thread_drops_answers_nothing() {
        let ui = Ui::new(drop);
        assert_eq!(ui.ask(|platform| platform.lock_supported()).await, None);
    }
}
