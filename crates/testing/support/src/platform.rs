use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use atria_core::ui::{LockScreen, LockState, Platform, Presented, Ui};

type StateWatch = Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>;
type ScreenWatch = Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>;
type ActivityWatch = Box<dyn FnMut() -> ControlFlow<()> + Send>;

#[derive(Default)]
struct Inner {
    state: Option<LockState>,
    states: Vec<StateWatch>,
    screens: Vec<ScreenWatch>,
    activities: Vec<ActivityWatch>,
    calls: Vec<&'static str>,
    /// Why `lock_session` fails, while it does.
    refusal: Option<String>,
    /// Whether a lock that is taken is confirmed at once.
    confirms: bool,
}

/// The UI thread's platform as a test has it: it records the calls a service makes, reports the
/// session lock to the watches a service placed, and takes or refuses a lock as the test says.
/// A [`Ui`] over it runs each request on the calling thread.
#[derive(Clone, Default)]
pub struct FakePlatform {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for FakePlatform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakePlatform").finish_non_exhaustive()
    }
}

impl FakePlatform {
    /// A platform with no lock, which takes a lock and confirms it at once, and an unlock never.
    #[must_use]
    pub fn new() -> Self {
        let platform = Self::default();
        platform.inner().confirms = true;
        platform
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The capability that runs requests on this platform.
    #[must_use]
    pub fn ui(&self) -> Ui {
        let platform = self.clone();
        Ui::new(move |job| job(&platform))
    }

    /// The calls made so far, in order: `lock`, `unlock`, `watchdog`, `kind`, `quit`.
    #[must_use]
    pub fn calls(&self) -> Vec<&'static str> {
        self.inner().calls.clone()
    }

    /// How many times `call` was made.
    #[must_use]
    pub fn count(&self, call: &str) -> usize {
        self.inner()
            .calls
            .iter()
            .filter(|made| **made == call)
            .count()
    }

    /// Makes `lock_session` fail with `reason`, or work again with `None`.
    pub fn refuse(&self, reason: Option<&str>) {
        self.inner().refusal = reason.map(str::to_owned);
    }

    /// Whether a lock that is taken is confirmed at once (the default) or waits for
    /// [`report`](Self::report). An unlock always waits for it.
    pub fn confirm_at_once(&self, confirms: bool) {
        self.inner().confirms = confirms;
    }

    /// The compositor's lock changed: every watch hears it, and one that breaks is dropped.
    pub fn report(&self, state: LockState) {
        let mut inner = self.inner();
        inner.state = Some(state);
        inner.states.retain_mut(|watch| watch(state).is_continue());
    }

    /// What the lock windows have of the keyboard and the screen changed.
    pub fn screen(&self, screen: LockScreen) {
        self.inner()
            .screens
            .retain_mut(|watch| watch(screen).is_continue());
    }

    /// A key, pointer or touch event reached a lock window.
    pub fn activity(&self) {
        self.inner()
            .activities
            .retain_mut(|watch| watch().is_continue());
    }

    /// How many watches of the lock are still placed: one a run dropped is gone after the next
    /// report.
    #[must_use]
    pub fn watching(&self) -> usize {
        self.inner().states.len()
    }
}

impl Platform for FakePlatform {
    fn lock_supported(&self) -> bool {
        true
    }

    fn lock_session(&self) -> Result<(), String> {
        let confirmed = {
            let mut inner = self.inner();
            inner.calls.push("lock");
            if let Some(reason) = &inner.refusal {
                return Err(reason.clone());
            }
            inner.confirms
        };
        if confirmed {
            self.report(LockState::Locked);
        }
        Ok(())
    }

    fn unlock_session(&self) {
        self.inner().calls.push("unlock");
    }

    fn watch_lock(&self, mut report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {
        let mut inner = self.inner();
        let current = inner.state.unwrap_or(LockState::Unlocked);
        if report(current).is_continue() {
            inner.states.push(report);
        }
    }

    fn watch_lock_screen(&self, report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {
        self.inner().screens.push(report);
    }

    fn watch_lock_activity(&self, report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {
        self.inner().activities.push(report);
    }

    fn watchdog_while_locked(&self) {
        self.inner().calls.push("watchdog");
    }

    fn set_lock_window_kind(&self, _present: bool) {
        self.inner().calls.push("kind");
    }

    fn request(&self, line: &str) -> Result<(), String> {
        Err(format!("not a request: `{line}`"))
    }

    fn after_presented(&self, _global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        done(Presented::NotShown);
    }

    fn quit(&self) {
        self.inner().calls.push("quit");
    }

    fn runtime_dir(&self) -> Option<PathBuf> {
        None
    }
}
