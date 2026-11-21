//! `Devices::connect` refuses outside a headless session, so a test never types into the user's
//! desktop. This binary alone changes the process environment, and does it in one test.

#![cfg(test)]

use std::path::Path;
use std::{env, fs};

use atria_headless_input::{Devices, Error, session_dir};

#[expect(
    unsafe_code,
    reason = "std makes changing the environment unsafe; this test binary has one test and no other thread"
)]
fn set(name: &str, value: &Path) {
    // SAFETY: the only test of this binary, so no other thread reads the environment meanwhile.
    unsafe { env::set_var(name, value) }
}

#[expect(
    unsafe_code,
    reason = "std makes changing the environment unsafe; this test binary has one test and no other thread"
)]
fn unset(name: &str) {
    // SAFETY: as in `set`.
    unsafe { env::remove_var(name) }
}

#[test]
fn connect_refuses_outside_a_headless_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session");
    let elsewhere = dir.path().join("elsewhere");
    for directory in [&session, &elsewhere] {
        fs::create_dir_all(directory).unwrap();
    }
    // stand-ins: neither is a socket, so even a wrongly accepted display would fail to connect
    fs::write(session.join("wayland-1"), "").unwrap();
    fs::write(elsewhere.join("wayland-1"), "").unwrap();
    set("XDG_RUNTIME_DIR", &session);
    set("WAYLAND_DISPLAY", Path::new("wayland-1"));

    unset("ATRIA_TEST_HEADLESS");
    assert!(matches!(Devices::connect(), Err(Error::NotInSession)));
    assert!(matches!(session_dir(), Err(Error::NotInSession)));

    set("ATRIA_TEST_HEADLESS", Path::new(""));
    assert!(matches!(Devices::connect(), Err(Error::NotInSession)));

    // the marker is set, and the display is another directory's
    set("ATRIA_TEST_HEADLESS", &session);
    set("XDG_RUNTIME_DIR", &elsewhere);
    assert!(matches!(
        Devices::connect(),
        Err(Error::OutsideSession { .. })
    ));
    assert!(matches!(session_dir(), Err(Error::OutsideSession { .. })));

    // inside the session the guard passes, and the stand-in is no socket
    set("XDG_RUNTIME_DIR", &session);
    assert!(matches!(Devices::connect(), Err(Error::Connect { .. })));
    assert_eq!(session_dir().unwrap(), session);
}
