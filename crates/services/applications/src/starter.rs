use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use atria_dbus::Launcher;

use crate::application::Invocation;

/// How the service starts what an application's `Exec` line came out as.
#[derive(Debug, Clone)]
pub enum Starter {
    /// Starts programs in scopes of the user's systemd manager, as a launcher does.
    Launcher(Launcher),
    /// Starts nothing and writes the invocations down; for tests.
    Recording(Recorded),
}

/// The invocations a [`Starter::Recording`] was asked to start.
#[derive(Debug, Clone, Default)]
pub struct Recorded(Arc<Mutex<Vec<Start>>>);

/// An invocation and the activation token it was started with.
type Start = (Invocation, Option<String>);

impl Recorded {
    /// Every invocation so far, oldest first.
    #[must_use]
    pub fn all(&self) -> Vec<Invocation> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(invocation, _)| invocation.clone())
            .collect()
    }

    /// The activation token each invocation was started with, oldest first.
    #[must_use]
    pub fn tokens(&self) -> Vec<Option<String>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(_, token)| token.clone())
            .collect()
    }
}

impl Starter {
    /// The machine's own: scopes of the user manager, which the first launch connects to.
    #[must_use]
    pub fn user() -> Self {
        Self::Launcher(Launcher::user())
    }

    /// A starter that starts nothing, and the record of what it was asked.
    #[must_use]
    pub fn recording() -> (Self, Recorded) {
        let recorded = Recorded::default();
        (Self::Recording(recorded.clone()), recorded)
    }

    /// Starts the program of the application with the desktop file id `id` and returns once it
    /// is started, without waiting for it to end, with `activation_token` as its startup
    /// notification.
    pub(crate) async fn start(
        &self,
        id: &str,
        invocation: &Invocation,
        activation_token: Option<String>,
    ) -> io::Result<()> {
        match self {
            Self::Launcher(launcher) => {
                let started = launcher
                    .with_activation_token(activation_token)
                    .launch_application(
                        id.strip_suffix(".desktop").unwrap_or(id),
                        invocation.directory.as_deref(),
                        &invocation.program,
                        &invocation.arguments,
                    )
                    .await;
                // tokio reaps a launch that is dropped
                started.map(drop)
            }
            Self::Recording(recorded) => {
                recorded
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((invocation.clone(), activation_token));
                Ok(())
            }
        }
    }
}
