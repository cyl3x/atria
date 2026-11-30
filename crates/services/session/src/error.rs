use atria_core::{Recover, Recovery};

/// A boxed error from a library, which keeps its type out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-session.
///
/// An action logind refuses isn't one: it's logged, and the service keeps running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The system bus or logind can't be asked which actions are allowed. A logind that isn't on
    /// the bus makes the service unavailable; anything else is retried.
    #[error("asking logind what {method} answers")]
    Logind {
        /// The `Can…` method that failed.
        method: &'static str,
        /// Why it failed.
        #[source]
        source: Source,
    },
    /// Following logind failed: subscribing to its signals, a signal stream that ended, or
    /// waiting for it to appear. The run is retried.
    #[error("following logind on the bus")]
    Watch(#[source] Source),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Logind { source, .. }
                if source
                    .downcast_ref::<zbus::Error>()
                    .is_some_and(atria_dbus::absent) =>
            {
                Recovery::Unavailable
            }
            _ => Recovery::Retry,
        }
    }
}
