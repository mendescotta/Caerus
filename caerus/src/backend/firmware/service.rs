// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether fwupd is there, and what its errors mean.

pub const FWUPD_BUS_NAME: &str = "org.freedesktop.fwupd";

/// Result of the bus probe: whether fwupd is listed and, when the bus
/// queries themselves failed, why (kept so the failure can be logged).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    pub listed: bool,
    pub errors: Vec<String>,
}

/// Combines the two bus query results. Errors are kept only when neither
/// query established that fwupd is present.
pub fn probe_result(
    has_owner: Result<glib::Variant, String>,
    activatable: Result<glib::Variant, String>,
) -> Probe {
    let listed = fwupd_listed(has_owner.as_ref().ok(), activatable.as_ref().ok());
    let errors = if listed {
        Vec::new()
    } else {
        [
            has_owner.err().map(|e| format!("NameHasOwner: {e}")),
            activatable
                .err()
                .map(|e| format!("ListActivatableNames: {e}")),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    Probe { listed, errors }
}

/// Whether the system bus names fwupd as running or activatable, given the
/// replies of `NameHasOwner` (`(b)`) and `ListActivatableNames` (`(as)`).
/// Malformed replies count as "no".
pub fn fwupd_listed(
    has_owner: Option<&glib::Variant>,
    activatable: Option<&glib::Variant>,
) -> bool {
    let owned = has_owner
        .and_then(|v| v.try_child_value(0))
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false);
    let activatable = activatable
        .and_then(|v| v.try_child_value(0))
        .and_then(|v| v.get::<Vec<String>>())
        .is_some_and(|names| names.iter().any(|n| n == FWUPD_BUS_NAME));
    owned || activatable
}

/// `GetDevices` answers "no hardware detected" with NothingToDo
/// (fu-engine.c `fu_engine_get_devices`): an empty list, not a failure.
pub fn is_nothing_to_do(remote_error_name: &str) -> bool {
    remote_error_name.ends_with(".NothingToDo")
}

/// `GetUpgrades` and `GetReleases` answer "nothing to update" / "no releases"
/// with NothingToDo, not an empty list (fu-engine.c). `NotFound` is not
/// included: it means the device itself is gone (`fu_device_list_get_by_id`),
/// which must not read as "up to date" or "no sibling releases".
pub fn is_no_upgrades_error(remote_error_name: &str) -> bool {
    is_nothing_to_do(remote_error_name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceEvent {
    Stopped,
    Started,
}

/// What a change of the daemon's bus name owner means, given whether the
/// owner was present before.
pub fn owner_transition(was_present: bool, is_present: bool) -> Option<ServiceEvent> {
    match (was_present, is_present) {
        (true, false) => Some(ServiceEvent::Stopped),
        (false, true) => Some(ServiceEvent::Started),
        _ => None,
    }
}
