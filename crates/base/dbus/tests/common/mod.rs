//! What the D-Bus tests share besides the kit's `PrivateBus`.

use std::time::Duration;

use zbus::Connection;

/// A wait that should end fails instead of hanging.
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);

/// A connection that owns `name`; dropping it releases the name.
pub(crate) async fn serve(address: &str, name: &str) -> Connection {
    zbus::connection::Builder::address(address)
        .name(name)
        .build()
        .await
        .unwrap()
}

pub(crate) fn unique(connection: &Connection) -> String {
    connection.unique_name().unwrap().to_string()
}
