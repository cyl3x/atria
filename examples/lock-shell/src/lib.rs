//! What the test shell and its fake polkit helper share: the fixed secret, and the check that
//! they run inside a headless session (docs/testing.md, "Walks"). Neither exists outside it: the
//! shell locks the session it runs in with a password that is in this file, and the helper takes
//! that password for polkit.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The password every lock accepts, and the fake polkit helper.
pub const PASSWORD: &str = "open-sesame";

/// The answer after which the fake polkit helper reports two failed fingerprint touches before it
/// refuses, as a reader does.
pub const TOUCHES: &str = "touch";

/// The session's directory when this process runs inside a headless session: the check the
/// end-to-end kit makes before it types or starts a shell (`ATRIA_TEST_HEADLESS` names the session
/// and the display is inside it), and the system bus is the session's own; else why not.
///
/// # Errors
///
/// A sentence for the log, naming what isn't the headless session's.
pub fn this_session() -> Result<PathBuf, String> {
    let session = atria_headless_input::session_dir().map_err(|error| error.to_string())?;
    check_system_bus(
        &session,
        std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").as_deref(),
    )?;
    Ok(session)
}

fn check_system_bus(session: &Path, system_bus: Option<&OsStr>) -> Result<(), String> {
    let own_bus = format!("unix:path={}/system-bus", session.display());
    if system_bus == Some(OsStr::new(&own_bus)) {
        Ok(())
    } else {
        Err("DBUS_SYSTEM_BUS_ADDRESS is not the headless session's system bus".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sessions_own_system_bus_is_accepted() {
        let session = Path::new("/run/user/1000/atria-headless/test");
        let own = format!("unix:path={}/system-bus", session.display());
        assert_eq!(check_system_bus(session, Some(OsStr::new(&own))), Ok(()));
    }

    #[test]
    fn a_system_bus_that_is_not_the_sessions_is_refused() {
        let session = Path::new("/run/user/1000/atria-headless/test");
        assert!(check_system_bus(session, None).is_err());
        let machine = Some(OsStr::new("unix:path=/run/dbus/system_bus_socket"));
        assert!(check_system_bus(session, machine).is_err());
    }
}
