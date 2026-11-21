use zbus::OwnedObjectPath;
use zbus::proxy::CacheProperties;
use zbus_systemd::login1::ManagerProxy;

use crate::Bus;

const NO_SESSION_FOR_PID: &str = "org.freedesktop.login1.NoSessionForPID";

/// This process's logind session. A shell started as a systemd user service belongs to none, so
/// logind's `auto` stands in for it: the user's graphical session, as polkit's own tools fall back.
///
/// # Errors
///
/// zbus's error: logind isn't on the bus, has no such session, or the connection broke.
pub async fn own_session(bus: &Bus) -> zbus::Result<OwnedObjectPath> {
    let manager = ManagerProxy::builder(bus.connection())
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    match manager.get_session_by_pid(std::process::id()).await {
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == NO_SESSION_FOR_PID => {
            manager.get_session("auto".to_owned()).await
        }
        other => other,
    }
}
