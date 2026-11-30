use atria_core::{Recover, Recovery};

/// A boxed error from a library, which keeps its type out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-appearance.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session bus or the portal can't be asked for the colour scheme, or answers something
    /// that isn't one. A portal that isn't on the bus makes the service unavailable; anything else
    /// is retried.
    #[error("asking the settings portal for the colour scheme")]
    Portal(#[source] Source),
    /// Following the portal's name on the bus, or waiting for the portal to appear, failed. The
    /// run is retried.
    #[error("watching the bus for the settings portal")]
    Watch(#[source] Source),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Portal(source)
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
