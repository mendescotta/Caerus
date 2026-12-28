// SPDX-License-Identifier: GPL-3.0-or-later
//! Firmware (fwupd) model, tolerant parsing and the pure policy around it:
//! metadata freshness, device problems and battery gating, install
//! verification and the `fwupdmgr` command lines. No D-Bus or GTK here (see
//! `firmware_dbus` and `firmware_cli`), so everything below is testable with
//! constructed `glib::Variant` values.
//!
//! fwupd's dictionaries (`a{sv}`) come from another process and grow keys
//! between versions: a missing key, a value of an unexpected type or an
//! unknown key is skipped, never a panic and never a failed parse of the
//! whole reply (only an entry without its identifying key is dropped).
//!
//! Behaviour relied on below was checked against fwupd 2.0.20
//! (github.com/fwupd/fwupd, tag 2.0.20): `libfwupd/fwupd-enums.h` (device
//! flags, `FWUPD_DEVICE_PROBLEM_*`, `FwupdUpdateState`),
//! `libfwupd/fwupd-remote.c` (a missing remote cache has mtime `G_MAXUINT64`,
//! `fwupd_remote_get_age`), `src/fu-util.c` (`install [DEVICE-ID|GUID]
//! [VERSION]`; `fu_util_update_device_with_release` requires the plain
//! UPDATABLE flag; the FDE warning is skipped by `--assume-yes`) and
//! `src/fu-engine.c` (`GetDevices` fails with NothingToDo, "No detected
//! devices", when there is no hardware).

mod command;
mod device;
mod install;
mod metadata;
mod parse;
mod service;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
mod version;

pub use command::{
    clean_log_line, describe_exit, find_fwupdmgr, fwupdmgr_from_env, install_args, refresh_args,
    tail_lines, valid_device_id, valid_version, LineSplitter,
};
pub use device::{device_flags, problem_reasons, update_state, FwDevice};
pub use install::{
    affected_by, battery_too_low, composite_fde_sibling, composite_siblings, consent_complete,
    install_affects_fde, install_block, revalidate_install, same_cabinet, verify_install, Approved,
    FwAffected, InstallBlock, InstallOutcome,
};
pub use metadata::{
    advanced_remotes, metadata_age, refresh_outcome, refresh_plan, MetadataAge, RefreshKind,
    RefreshPlan, STALE_AFTER_SECS,
};
pub use parse::{
    daemon_props, parse_checksums, parse_device, parse_devices, parse_release, parse_releases,
    parse_remote, parse_remotes,
};
pub use service::{
    fwupd_listed, is_no_upgrades_error, is_nothing_to_do, owner_transition, probe_result, Probe,
    ServiceEvent, FWUPD_BUS_NAME,
};
pub use version::{version_match, VersionMatch};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FwRelease {
    pub version: String,
    pub summary: String,
    pub vendor: String,
    /// LVFS "read more" page, exactly as the metadata gave it: validate with
    /// `ui::widgets::web_url` before making it clickable.
    pub details_url: String,
    pub remote_id: String,
    /// Checksums of the cabinet (lowercase hex), as fwupd's `Checksum`
    /// (comma separated) lists them. They identify the exact cabinet.
    pub checksums: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FwRemote {
    pub id: String,
    pub enabled: bool,
    pub kind: u32,
    /// Unix time the remote's metadata was last written. 0 and `u64::MAX`
    /// (fwupd's value for a missing cache file) both mean "never".
    pub modification_time: u64,
}

/// The daemon properties used for gating; absent ones stay `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DaemonProps {
    pub battery_level: Option<u32>,
    pub battery_threshold: Option<u32>,
}
