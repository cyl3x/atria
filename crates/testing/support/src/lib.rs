//! The test kit the service crates share: a private `dbus-daemon`, an actor run on the current
//! `LocalSet` with its events by type and the check that none came, the properties a global's
//! view would show, the UI thread's platform as a test has it, and the wait for a value. A
//! dev-dependency only; it owns no fakes of any service.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test support: failing the test is its job"
)]

mod bus;
mod platform;
mod probe;
mod running;

pub use bus::PrivateBus;
pub use platform::FakePlatform;
pub use probe::Properties;
pub use running::{Caller, PATIENCE, Running, until};
