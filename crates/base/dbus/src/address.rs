//! Where the buses are, as D-Bus libraries find them.

/// The system bus's address: `$DBUS_SYSTEM_BUS_ADDRESS`, or the D-Bus specification's
/// `unix:path=/var/run/dbus/system_bus_socket` where that's unset. A set variable that isn't an
/// address is returned as it is, so connecting to it fails with the address in the error.
#[must_use]
pub fn system_bus_address() -> String {
    zbus::Address::system().map_or_else(
        |_| std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap_or_default(),
        |address| address.to_string(),
    )
}

/// The session bus's address: `$DBUS_SESSION_BUS_ADDRESS`, or `unix:path=$XDG_RUNTIME_DIR/bus`
/// where that's unset, or systemd's `unix:path=/run/user/<uid>/bus` where that is too. A set
/// variable that isn't an address is returned as it is, so connecting to it fails with the
/// address in the error. Without a session bus there, connecting fails and the service
/// retries.
#[must_use]
pub fn session_bus_address() -> String {
    zbus::Address::session().map_or_else(
        |_| std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default(),
        |address| address.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_bus_always_has_an_address() {
        assert_ne!(system_bus_address(), "");
    }

    #[test]
    fn the_session_bus_always_has_an_address() {
        assert_ne!(session_bus_address(), "");
    }
}
