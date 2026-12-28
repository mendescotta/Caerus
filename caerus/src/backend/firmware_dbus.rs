// SPDX-License-Identifier: GPL-3.0-or-later
//! Async (never blocking the GTK thread) client for the fwupd daemon on the
//! system bus. Read-only: `GetDevices`, `GetUpgrades`, `GetRemotes`, the
//! daemon properties and the change signals. Installing and refreshing go
//! through `fwupdmgr` (see `firmware_cli`).
use crate::backend::firmware::{
    affected_by, composite_siblings, daemon_props, is_no_upgrades_error, is_nothing_to_do,
    parse_devices, parse_releases, parse_remotes, probe_result, DaemonProps, FwAffected, FwDevice,
    FwRelease, FwRemote, Probe, FWUPD_BUS_NAME,
};
use gio::prelude::*;

const OBJECT_PATH: &str = "/";
const INTERFACE: &str = "org.freedesktop.fwupd";

/// What the daemon told us changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// A device appeared, went away or changed, or the daemon said "changed".
    Devices,
    /// A daemon property (battery, ...) changed.
    Properties,
    /// The bus connection closed (the bus went away).
    BusClosed,
    /// The daemon's name gained (`true`) or lost (`false`) its owner.
    Owner(bool),
}

fn bus_error(error: &glib::Error) -> String {
    format!("Cannot connect to the system D-Bus: {}", error.message())
}

/// The daemon's own error text, without the `GDBus.Error:...` prefix.
fn call_error(error: &glib::Error) -> String {
    let mut error = error.clone();
    if gio::DBusError::is_remote_error(&error) {
        gio::DBusError::strip_remote_error(&mut error);
    }
    error.message().to_string()
}

/// A connection to the system bus of its own. The shared one from
/// `bus_get` exits the whole process when the bus goes away, so it is not
/// used; this one reports its closing through `Change::BusClosed` instead.
async fn private_connection() -> Result<gio::DBusConnection, String> {
    let address = gio::dbus_address_get_for_bus_sync(gio::BusType::System, gio::Cancellable::NONE)
        .map_err(|e| bus_error(&e))?;
    let connection = gio::DBusConnection::for_address_future(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
    )
    .await
    .map_err(|e| bus_error(&e))?;
    connection.set_exit_on_close(false);
    Ok(connection)
}

/// Whether the system bus names fwupd as running or activatable. Neither
/// query starts the daemon. `Err` means the bus itself is unreachable; the
/// errors of the two queries are kept in the result.
pub async fn probe() -> Result<Probe, String> {
    let connection = private_connection().await?;
    let call = |method: &'static str, params: Option<glib::Variant>| {
        let connection = connection.clone();
        async move {
            connection
                .call_future(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    method,
                    params.as_ref(),
                    None,
                    gio::DBusCallFlags::NONE,
                    5000,
                )
                .await
                .map_err(|e| call_error(&e))
        }
    };
    let owner = call("NameHasOwner", Some((FWUPD_BUS_NAME,).to_variant())).await;
    let activatable = call("ListActivatableNames", None).await;
    // Both answers are in; the connection is dropped either way.
    let _ = connection.close_future().await;
    Ok(probe_result(owner, activatable))
}

/// A proxy for the daemon on a private bus connection. Creating it may
/// start the daemon (D-Bus activation) and loads its properties.
pub async fn connect() -> Result<gio::DBusProxy, String> {
    let connection = private_connection().await?;
    gio::DBusProxy::new_future(
        &connection,
        gio::DBusProxyFlags::NONE,
        None,
        Some(FWUPD_BUS_NAME),
        OBJECT_PATH,
        INTERFACE,
    )
    .await
    .map_err(|e| call_error(&e))
}

async fn call(
    proxy: &gio::DBusProxy,
    method: &str,
    params: Option<&glib::Variant>,
) -> Result<glib::Variant, glib::Error> {
    proxy
        .call_future(method, params, gio::DBusCallFlags::NONE, 30_000)
        .await
}

pub async fn fetch_devices(proxy: &gio::DBusProxy) -> Result<Vec<FwDevice>, String> {
    match call(proxy, "GetDevices", None).await {
        Ok(reply) => Ok(parse_devices(&reply)),
        // No hardware detected is an answer, not a failure.
        Err(e) if gio::DBusError::remote_error(&e).is_some_and(|name| is_nothing_to_do(&name)) => {
            Ok(Vec::new())
        }
        Err(e) => Err(call_error(&e)),
    }
}

/// Upgrades offered for `device_id`, newest first. "Nothing to update"
/// (NothingToDo) is an empty list, not an error; a vanished device
/// (NotFound) is one.
pub async fn fetch_upgrades(
    proxy: &gio::DBusProxy,
    device_id: &str,
) -> Result<Vec<FwRelease>, String> {
    match call(proxy, "GetUpgrades", Some(&(device_id,).to_variant())).await {
        Ok(reply) => Ok(parse_releases(&reply)),
        Err(e)
            if gio::DBusError::remote_error(&e).is_some_and(|name| is_no_upgrades_error(&name)) =>
        {
            Ok(Vec::new())
        }
        Err(e) => Err(call_error(&e)),
    }
}

/// Every release `device_id` has in the metadata, upgrades and downgrades
/// (what `fwupdmgr` itself consults for composite devices). "No releases"
/// (NothingToDo) is an empty list; a vanished device (NotFound) is an error.
pub async fn fetch_releases(
    proxy: &gio::DBusProxy,
    device_id: &str,
) -> Result<Vec<FwRelease>, String> {
    match call(proxy, "GetReleases", Some(&(device_id,).to_variant())).await {
        Ok(reply) => Ok(parse_releases(&reply)),
        Err(e)
            if gio::DBusError::remote_error(&e).is_some_and(|name| is_no_upgrades_error(&name)) =>
        {
            Ok(Vec::new())
        }
        Err(e) => Err(call_error(&e)),
    }
}

/// The other components of `device`'s composite device that `release`
/// would also flash, as far as the daemon's release metadata says. Any
/// lookup failure is an error: an incomplete list must not be treated as an
/// empty one.
///
/// Known limit: `GetReleases` describes repository metadata, not the
/// components inside the cabinet, and fwupd builds its install tasks from the
/// cabinet itself. A sibling the cabinet matches but the metadata does not
/// list is not found here. The only D-Bus call that lists a cabinet's
/// matching devices without installing is `GetDetails`, and it needs the
/// cabinet's bytes; Caerus does not download cabinets (see `install_args`).
/// Composite siblings are therefore a best-effort review, not a guarantee.
pub async fn fetch_affected(
    proxy: &gio::DBusProxy,
    devices: &[FwDevice],
    device: &FwDevice,
    release: &FwRelease,
) -> Result<Vec<FwAffected>, String> {
    let mut affected = Vec::new();
    for sibling in composite_siblings(device, devices) {
        let releases = fetch_releases(proxy, &sibling.id).await.map_err(|e| {
            format!(
                "Could not check what else this update applies to ({}): {e}",
                sibling.name
            )
        })?;
        affected.extend(affected_by(release, sibling, &releases));
    }
    affected.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(affected)
}

pub async fn fetch_remotes(proxy: &gio::DBusProxy) -> Result<Vec<FwRemote>, String> {
    call(proxy, "GetRemotes", None)
        .await
        .map(|reply| parse_remotes(&reply))
        .map_err(|e| call_error(&e))
}

/// The gating properties from the proxy's cache; absent ones are `None`.
pub fn read_props(proxy: &gio::DBusProxy) -> DaemonProps {
    daemon_props(|name| proxy.cached_property(name))
}

/// Calls `on_change` for the daemon's device signals, property changes,
/// the bus connection closing and changes of the daemon's name owner. The
/// handlers live as long as the proxy. (`connect_g_signal` and
/// `connect_closed` demand Send + Sync closures; the signals are emitted on
/// the main thread, so they are connected directly.)
pub fn watch(proxy: &gio::DBusProxy, on_change: impl Fn(Change) + Clone + 'static) {
    let signals = on_change.clone();
    proxy.connect_local("g-signal", false, move |args| {
        let signal = args.get(2).and_then(|v| v.get::<String>().ok())?;
        if matches!(
            signal.as_str(),
            "Changed" | "DeviceAdded" | "DeviceRemoved" | "DeviceChanged"
        ) {
            signals(Change::Devices);
        }
        None
    });
    let properties = on_change.clone();
    proxy.connect_local("g-properties-changed", false, move |_| {
        properties(Change::Properties);
        None
    });
    let owner = on_change.clone();
    proxy.connect_notify_local(Some("g-name-owner"), move |proxy, _| {
        owner(Change::Owner(proxy.name_owner().is_some()));
    });
    let connection = proxy.connection();
    connection.connect_local("closed", false, move |_| {
        on_change(Change::BusClosed);
        None
    });
}

/// Whether the daemon currently owns its bus name.
pub fn has_owner(proxy: &gio::DBusProxy) -> bool {
    proxy.name_owner().is_some()
}
