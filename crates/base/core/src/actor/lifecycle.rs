//! Whether a service runs, as the UI thread sees it: [`Lifecycle`], one per service, which the
//! runtime drives as windows reference the service and stop referencing it.

/// Where a service is in its life.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not running: never started, or its stop has ended.
    #[default]
    Stopped,
    /// Started, and not told to stop.
    Running,
    /// Told to stop; its stop hasn't ended yet.
    Stopping,
}

/// What the runtime does after a call to [`Lifecycle`]: the machine decides, the runtime acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Start the service now.
    Start,
    /// Stop the service now, and call [`Lifecycle::stopped`] once its stop has ended.
    Stop,
    /// Nothing now: a stop is under way, and the start waits for it.
    Wait,
    /// Nothing: the service already is where it was asked to be.
    Nothing,
}

/// The life of one service on the UI thread: running, stopping, stopped.
///
/// A start during a stop waits for the stop: a service that starts again while its last run still
/// holds its D-Bus names, its sockets or its devices would find them taken. The machine only
/// decides; the runtime starts and stops the service as each [`Step`] says.
#[derive(Debug, Default)]
pub struct Lifecycle {
    phase: Phase,
    /// A start came while the service was stopping.
    start_waits: bool,
}

impl Lifecycle {
    /// A service that doesn't run.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Where the service is.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The service is wanted: [`Step::Start`] when it is stopped, [`Step::Wait`] while it stops
    /// (it starts once the stop has ended), [`Step::Nothing`] while it runs.
    pub fn start(&mut self) -> Step {
        match self.phase {
            Phase::Stopped => {
                self.phase = Phase::Running;
                Step::Start
            }
            Phase::Stopping => {
                self.start_waits = true;
                Step::Wait
            }
            Phase::Running => Step::Nothing,
        }
    }

    /// The service isn't wanted any more: [`Step::Stop`] while it runs; while it stops, a start
    /// that waited is dropped.
    pub fn stop(&mut self) -> Step {
        match self.phase {
            Phase::Running => {
                self.phase = Phase::Stopping;
                Step::Stop
            }
            Phase::Stopping => {
                self.start_waits = false;
                Step::Nothing
            }
            Phase::Stopped => Step::Nothing,
        }
    }

    /// The stop the runtime made has ended: [`Step::Start`] when a start waited for it.
    pub fn stopped(&mut self) -> Step {
        if self.phase != Phase::Stopping {
            return Step::Nothing;
        }
        if std::mem::take(&mut self.start_waits) {
            self.phase = Phase::Running;
            Step::Start
        } else {
            self.phase = Phase::Stopped;
            Step::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_during_a_stop_waits_for_the_stop() {
        let mut life = Lifecycle::new();
        assert_eq!(life.start(), Step::Start);
        assert_eq!(life.start(), Step::Nothing);
        assert_eq!(life.stop(), Step::Stop);
        assert_eq!(life.phase(), Phase::Stopping);
        assert_eq!(life.start(), Step::Wait, "not while the old run lets go");
        assert_eq!(life.stopped(), Step::Start);
        assert_eq!(life.phase(), Phase::Running);
    }

    #[test]
    fn a_stop_after_a_waiting_start_drops_the_start() {
        let mut life = Lifecycle::new();
        life.start();
        life.stop();
        assert_eq!(life.start(), Step::Wait);
        assert_eq!(life.stop(), Step::Nothing);
        assert_eq!(life.stopped(), Step::Nothing);
        assert_eq!(life.phase(), Phase::Stopped);
        assert_eq!(life.start(), Step::Start);
    }

    #[test]
    fn steps_that_change_nothing_say_so() {
        let mut life = Lifecycle::new();
        assert_eq!(life.stop(), Step::Nothing);
        assert_eq!(life.stopped(), Step::Nothing);
        life.start();
        assert_eq!(
            life.stopped(),
            Step::Nothing,
            "a running service didn't stop"
        );
        assert_eq!(life.phase(), Phase::Running);
    }
}
