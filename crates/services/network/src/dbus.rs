//! NetworkManager's D-Bus API, as far as the service uses it. Every call carries `NO_AUTO_START`:
//! a shell must not start a NetworkManager the user stopped. zbus leaves the connection's method
//! timeout out for a call with flags, so every call goes through [`atria_dbus::call_no_autostart`],
//! which puts the timeout back.

use std::collections::HashMap;

use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

pub(crate) const NM: &str = "org.freedesktop.NetworkManager";
pub(crate) const NM_PATH: &str = "/org/freedesktop/NetworkManager";
pub(crate) const MANAGER: &str = "org.freedesktop.NetworkManager";
pub(crate) const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
pub(crate) const WIRED: &str = "org.freedesktop.NetworkManager.Device.Wired";
pub(crate) const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub(crate) const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub(crate) const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
pub(crate) const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
pub(crate) const IP6: &str = "org.freedesktop.NetworkManager.IP6Config";
pub(crate) const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
pub(crate) const SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";

/// A dictionary of properties, as `GetSettings` returns each setting and `AddressData` each
/// address.
pub(crate) type Dict = HashMap<String, OwnedVariant>;
/// A connection's settings as `GetSettings` returns them: setting name, then property.
pub(crate) type SettingsDict = HashMap<String, Dict>;
/// A connection's settings to send.
pub(crate) type NewSettings<'a> = HashMap<&'a str, HashMap<&'a str, Variant<'a>>>;

const SETTINGS_PATH: ObjectPath<'static> =
    ObjectPath::from_static_str_unchecked("/org/freedesktop/NetworkManager/Settings");
const AGENT_MANAGER_PATH: ObjectPath<'static> =
    ObjectPath::from_static_str_unchecked("/org/freedesktop/NetworkManager/AgentManager");
const AGENT_MANAGER: &str = "org.freedesktop.NetworkManager.AgentManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// `/`, which NetworkManager's object path properties and arguments use for "none".
pub(crate) const NONE: ObjectPath<'static> = ObjectPath::from_static_str_unchecked("/");

/// One call of NetworkManager's, with `NO_AUTO_START` and the method timeout.
async fn call<B, R>(
    connection: &Connection,
    path: &ObjectPath<'_>,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    atria_dbus::call_no_autostart(connection, NM, path, interface, method, body).await
}

/// Sets a property of an object.
pub(crate) async fn set_property(
    connection: &Connection,
    path: &ObjectPath<'_>,
    interface: &str,
    name: &str,
    value: &Variant<'_>,
) -> zbus::Result<()> {
    call(
        connection,
        path,
        PROPERTIES,
        "Set",
        &(interface, name, value),
    )
    .await
}

/// Every property of one interface of an object.
pub(crate) async fn get_all(
    connection: &Connection,
    path: &ObjectPath<'_>,
    interface: &str,
) -> zbus::Result<Dict> {
    call(connection, path, PROPERTIES, "GetAll", &(interface,)).await
}

/// Activates the saved connection `profile` on `device`, or on any with `NONE`.
pub(crate) async fn activate_connection(
    connection: &Connection,
    profile: &ObjectPath<'_>,
    device: &ObjectPath<'_>,
    specific_object: &ObjectPath<'_>,
) -> zbus::Result<OwnedObjectPath> {
    let body = (profile, device, specific_object);
    let path = ObjectPath::from_static_str_unchecked(NM_PATH);
    call(connection, &path, MANAGER, "ActivateConnection", &body).await
}

/// The profile's path and the active connection's, and the result dictionary. NetworkManager
/// 1.16 and later; `options` says where the profile lives (`persist`).
pub(crate) async fn add_and_activate_connection2(
    connection: &Connection,
    settings: &NewSettings<'_>,
    device: &ObjectPath<'_>,
    specific_object: &ObjectPath<'_>,
    options: &HashMap<&str, Variant<'_>>,
) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath, Dict)> {
    let body = (settings, device, specific_object, options);
    let path = ObjectPath::from_static_str_unchecked(NM_PATH);
    call(
        connection,
        &path,
        MANAGER,
        "AddAndActivateConnection2",
        &body,
    )
    .await
}

pub(crate) async fn deactivate_connection(
    connection: &Connection,
    active_connection: &ObjectPath<'_>,
) -> zbus::Result<()> {
    let path = ObjectPath::from_static_str_unchecked(NM_PATH);
    call(
        connection,
        &path,
        MANAGER,
        "DeactivateConnection",
        &(active_connection,),
    )
    .await
}

/// Wakes NetworkManager (`true`) or puts it to sleep.
pub(crate) async fn enable(connection: &Connection, enable: bool) -> zbus::Result<()> {
    let path = ObjectPath::from_static_str_unchecked(NM_PATH);
    call(connection, &path, MANAGER, "Enable", &(enable,)).await
}

pub(crate) async fn list_connections(
    connection: &Connection,
) -> zbus::Result<Vec<OwnedObjectPath>> {
    call(connection, &SETTINGS_PATH, SETTINGS, "ListConnections", &()).await
}

/// The settings without their secrets, which only `GetSecrets` returns.
pub(crate) async fn get_settings(
    connection: &Connection,
    profile: &ObjectPath<'_>,
) -> zbus::Result<SettingsDict> {
    call(connection, profile, SETTINGS_CONNECTION, "GetSettings", &()).await
}

/// Replaces the profile's settings with `settings`, which may leave the secrets out: then
/// NetworkManager keeps the profile's own. `flags` 0 keeps where the profile lives, in memory
/// or on disk.
pub(crate) async fn update2(
    connection: &Connection,
    profile: &ObjectPath<'_>,
    settings: &SettingsDict,
    flags: u32,
    args: &HashMap<&str, Variant<'_>>,
) -> zbus::Result<Dict> {
    let body = (settings, flags, args);
    call(connection, profile, SETTINGS_CONNECTION, "Update2", &body).await
}

/// Writes a profile that only lives in memory to disk.
pub(crate) async fn save(connection: &Connection, profile: &ObjectPath<'_>) -> zbus::Result<()> {
    call(connection, profile, SETTINGS_CONNECTION, "Save", &()).await
}

pub(crate) async fn delete(connection: &Connection, profile: &ObjectPath<'_>) -> zbus::Result<()> {
    call(connection, profile, SETTINGS_CONNECTION, "Delete", &()).await
}

pub(crate) async fn disconnect(
    connection: &Connection,
    device: &ObjectPath<'_>,
) -> zbus::Result<()> {
    call(connection, device, DEVICE, "Disconnect", &()).await
}

pub(crate) async fn request_scan(
    connection: &Connection,
    device: &ObjectPath<'_>,
    options: &HashMap<&str, Variant<'_>>,
) -> zbus::Result<()> {
    call(connection, device, WIRELESS, "RequestScan", &(options,)).await
}

pub(crate) async fn register_with_capabilities(
    connection: &Connection,
    identifier: &str,
    capabilities: u32,
) -> zbus::Result<()> {
    let body = (identifier, capabilities);
    call(
        connection,
        &AGENT_MANAGER_PATH,
        AGENT_MANAGER,
        "RegisterWithCapabilities",
        &body,
    )
    .await
}

pub(crate) async fn unregister(connection: &Connection) -> zbus::Result<()> {
    call(
        connection,
        &AGENT_MANAGER_PATH,
        AGENT_MANAGER,
        "Unregister",
        &(),
    )
    .await
}
