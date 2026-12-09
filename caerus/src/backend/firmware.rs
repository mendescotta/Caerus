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
use std::path::{Path, PathBuf};

pub const FWUPD_BUS_NAME: &str = "org.freedesktop.fwupd";

/// Metadata older than this is reported stale.
pub const STALE_AFTER_SECS: u64 = 24 * 60 * 60;

/// `FWUPD_BATTERY_LEVEL_INVALID`: the daemon reports "unknown" (or "on AC").
const BATTERY_LEVEL_INVALID: u32 = 101;

/// `FwupdRemoteKind`: a remote whose metadata is downloaded.
const REMOTE_KIND_DOWNLOAD: u32 = 1;

/// `FwupdDeviceFlags` bits this page reads (fwupd-enums.h).
pub mod device_flags {
    pub const INTERNAL: u64 = 1 << 0;
    pub const UPDATABLE: u64 = 1 << 1;
    pub const REQUIRE_AC: u64 = 1 << 3;
    pub const LOCKED: u64 = 1 << 4;
    pub const NEEDS_REBOOT: u64 = 1 << 8;
    pub const NEEDS_SHUTDOWN: u64 = 1 << 17;
    pub const INSTALL_ALL_RELEASES: u64 = 1 << 31;
    pub const UPDATABLE_HIDDEN: u64 = 1 << 37;
    pub const AFFECTS_FDE: u64 = 1 << 45;
}

/// `FwupdUpdateState` values (fwupd-enums.h).
pub mod update_state {
    pub const PENDING: u32 = 1;
    pub const FAILED: u32 = 3;
    pub const NEEDS_REBOOT: u32 = 4;
    pub const FAILED_TRANSIENT: u32 = 5;
}

/// `FWUPD_DEVICE_PROBLEM_*` bits (fwupd-enums.h) with the wording shown.
/// fwupd clears UPDATABLE while any problem is set, so every bit blocks an
/// update; unknown bits block too, with a generic reason.
const PROBLEMS: [(u64, &str); 14] = [
    (1 << 0, "the system battery is too low"),
    (1 << 1, "the device is unreachable"),
    (1 << 2, "the device battery is too low"),
    (1 << 3, "an update is already pending"),
    (1 << 4, "AC power is required"),
    (1 << 5, "the laptop lid is closed"),
    (1 << 6, "the device is emulated"),
    (1 << 7, "a license is missing"),
    (1 << 8, "the system is inhibiting updates"),
    (1 << 9, "an update is in progress"),
    (1 << 10, "the device is in use"),
    (1 << 11, "a display is required"),
    (1 << 12, "another device has priority"),
    (1 << 13, "the platform is insecure"),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FwDevice {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub summary: String,
    pub flags: u64,
    /// `FWUPD_DEVICE_PROBLEM_*` bits.
    pub problems: u64,
    pub update_state: u32,
    pub update_error: String,
    /// Devices with the same non-empty id belong to one composite device
    /// (a dock and its hub, ...); one cabinet can update several of them.
    pub composite_id: String,
}

impl FwDevice {
    pub fn has(&self, flag: u64) -> bool {
        self.flags & flag != 0
    }

    /// Worth listing: updatable now, or updatable once a problem (AC power,
    /// lid, ...) is fixed. Whether it can be installed is `install_block`.
    pub fn is_updatable(&self) -> bool {
        self.has(device_flags::UPDATABLE) || self.has(device_flags::UPDATABLE_HIDDEN)
    }

    /// The error fwupd recorded for the last failed update, if it failed.
    pub fn last_update_failure(&self) -> Option<&str> {
        let failed = matches!(
            self.update_state,
            update_state::FAILED | update_state::FAILED_TRANSIENT
        );
        (failed && !self.update_error.trim().is_empty()).then(|| self.update_error.trim())
    }

    /// Whether the update can replace disk-encryption secrets (TPM/firmware
    /// measurements), so the recovery key may be asked for afterwards.
    pub fn affects_fde(&self) -> bool {
        self.has(device_flags::AFFECTS_FDE)
    }

    /// Short labels for the flags worth showing.
    pub fn flag_labels(&self) -> Vec<&'static str> {
        [
            (device_flags::UPDATABLE, "Updatable"),
            (device_flags::UPDATABLE_HIDDEN, "Updatable"),
            (device_flags::INTERNAL, "Internal"),
            (device_flags::REQUIRE_AC, "Requires AC power"),
            (device_flags::LOCKED, "Locked"),
            (device_flags::NEEDS_REBOOT, "Needs reboot"),
            (device_flags::NEEDS_SHUTDOWN, "Needs shutdown"),
            (device_flags::AFFECTS_FDE, "Affects disk encryption"),
        ]
        .into_iter()
        .filter(|(bit, _)| self.has(*bit))
        .map(|(_, label)| label)
        .fold(Vec::new(), |mut labels, label| {
            if !labels.contains(&label) {
                labels.push(label);
            }
            labels
        })
    }
}

/// The reasons named by `problems`, in bit order; unknown bits add one
/// generic entry.
pub fn problem_reasons(problems: u64) -> Vec<String> {
    let mut known = 0;
    let mut reasons: Vec<String> = PROBLEMS
        .iter()
        .filter(|(bit, _)| problems & bit != 0)
        .map(|(bit, text)| {
            known |= bit;
            (*text).to_string()
        })
        .collect();
    if problems & !known != 0 {
        reasons.push("fwupd reports another problem".to_string());
    }
    reasons
}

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

// ---------------------------------------------------------------------------
// Variant helpers

/// Entries of an `a{sv}` variant, or none for any other type.
fn dict_of(variant: &glib::Variant) -> Option<glib::VariantDict> {
    variant
        .type_()
        .is_subtype_of(glib::VariantTy::VARDICT)
        .then(|| glib::VariantDict::new(Some(variant)))
}

fn lookup_string(dict: &glib::VariantDict, key: &str) -> Option<String> {
    dict.lookup_value(key, None)?.get::<String>()
}

fn lookup_bool(dict: &glib::VariantDict, key: &str) -> Option<bool> {
    dict.lookup_value(key, None)?.get::<bool>()
}

/// An unsigned integer of any of the widths fwupd has used for a key.
fn lookup_uint(dict: &glib::VariantDict, key: &str) -> Option<u64> {
    let value = dict.lookup_value(key, None)?;
    value
        .get::<u64>()
        .or_else(|| value.get::<u32>().map(u64::from))
        .or_else(|| value.get::<u16>().map(u64::from))
        .or_else(|| value.get::<u8>().map(u64::from))
        .or_else(|| value.get::<i64>().and_then(|v| u64::try_from(v).ok()))
        .or_else(|| value.get::<i32>().and_then(|v| u64::try_from(v).ok()))
}

/// The dictionaries of a `aa{sv}` reply or of its `(aa{sv})` wrapper.
fn dict_list(reply: &glib::Variant) -> Vec<glib::Variant> {
    let list = if reply.type_().is_subtype_of(glib::VariantTy::TUPLE) {
        reply.try_child_value(0)
    } else {
        Some(reply.clone())
    };
    let Some(list) = list.filter(|l| {
        l.type_()
            .is_subtype_of(glib::VariantTy::new("aa{sv}").unwrap_or(glib::VariantTy::ANY))
    }) else {
        return Vec::new();
    };
    list.iter().collect()
}

// ---------------------------------------------------------------------------
// Parsing

pub fn parse_device(dict: &glib::Variant) -> Option<FwDevice> {
    let dict = dict_of(dict)?;
    let id = lookup_string(&dict, "DeviceId").filter(|id| !id.is_empty())?;
    let name = lookup_string(&dict, "Name")
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Unknown device".to_string());
    Some(FwDevice {
        id,
        name,
        vendor: lookup_string(&dict, "Vendor").unwrap_or_default(),
        version: lookup_string(&dict, "Version").unwrap_or_default(),
        summary: lookup_string(&dict, "Summary").unwrap_or_default(),
        flags: lookup_uint(&dict, "Flags").unwrap_or(0),
        problems: lookup_uint(&dict, "Problems").unwrap_or(0),
        update_state: lookup_uint(&dict, "UpdateState")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0),
        update_error: lookup_string(&dict, "UpdateError").unwrap_or_default(),
        composite_id: lookup_string(&dict, "CompositeId").unwrap_or_default(),
    })
}

/// Devices of a `GetDevices` reply, in the daemon's order.
pub fn parse_devices(reply: &glib::Variant) -> Vec<FwDevice> {
    dict_list(reply).iter().filter_map(parse_device).collect()
}

pub fn parse_release(dict: &glib::Variant) -> Option<FwRelease> {
    let dict = dict_of(dict)?;
    let version = lookup_string(&dict, "Version").filter(|v| !v.is_empty())?;
    Some(FwRelease {
        version,
        summary: lookup_string(&dict, "Summary").unwrap_or_default(),
        vendor: lookup_string(&dict, "Vendor").unwrap_or_default(),
        details_url: lookup_string(&dict, "DetailsUrl").unwrap_or_default(),
        remote_id: lookup_string(&dict, "RemoteId").unwrap_or_default(),
        checksums: lookup_string(&dict, "Checksum")
            .map(|joined| parse_checksums(&joined))
            .unwrap_or_default(),
    })
}

/// fwupd joins a release's checksums with commas (fwupd-release.c).
pub fn parse_checksums(joined: &str) -> Vec<String> {
    joined
        .split(',')
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect()
}

/// Whether two releases are the same cabinet: they share a checksum.
pub fn same_cabinet(a: &FwRelease, b: &FwRelease) -> bool {
    a.checksums.iter().any(|c| b.checksums.contains(c))
}

/// Releases of a `GetUpgrades` reply, newest first as the daemon sorts them.
pub fn parse_releases(reply: &glib::Variant) -> Vec<FwRelease> {
    dict_list(reply).iter().filter_map(parse_release).collect()
}

pub fn parse_remote(dict: &glib::Variant) -> Option<FwRemote> {
    let dict = dict_of(dict)?;
    let id = lookup_string(&dict, "RemoteId").filter(|id| !id.is_empty())?;
    Some(FwRemote {
        id,
        enabled: lookup_bool(&dict, "Enabled").unwrap_or(false),
        kind: lookup_uint(&dict, "Type")
            .and_then(|k| u32::try_from(k).ok())
            .unwrap_or(0),
        modification_time: lookup_uint(&dict, "ModificationTime").unwrap_or(0),
    })
}

pub fn parse_remotes(reply: &glib::Variant) -> Vec<FwRemote> {
    dict_list(reply).iter().filter_map(parse_remote).collect()
}

/// Reads the gating properties through `get` (a D-Bus property cache, or a
/// dictionary in tests); anything missing or of another type stays `None`.
pub fn daemon_props(get: impl Fn(&str) -> Option<glib::Variant>) -> DaemonProps {
    DaemonProps {
        battery_level: get("BatteryLevel").and_then(|v| v.get::<u32>()),
        battery_threshold: get("BatteryThreshold").and_then(|v| v.get::<u32>()),
    }
}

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

// ---------------------------------------------------------------------------
// Metadata freshness

/// How fresh the metadata of the enabled download remotes is, judged by the
/// worst one (a missing cache beats any age).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataAge {
    /// No enabled download remote: there is nothing to refresh.
    NoRemotes,
    /// This remote has no downloaded metadata.
    Missing(String),
    /// Age in seconds of the stalest remote's metadata.
    Age { secs: u64, remote: String },
}

pub fn metadata_age(remotes: &[FwRemote], now: u64) -> MetadataAge {
    let mut worst = MetadataAge::NoRemotes;
    for remote in remotes
        .iter()
        .filter(|r| r.enabled && r.kind == REMOTE_KIND_DOWNLOAD)
    {
        // Like fwupd_remote_get_age(): a time in the future is unavailable.
        let missing = remote.modification_time == 0 || remote.modification_time > now;
        match (&worst, missing) {
            (MetadataAge::Missing(_), _) => {}
            (_, true) => worst = MetadataAge::Missing(remote.id.clone()),
            (current, false) => {
                let secs = now - remote.modification_time;
                let older = match current {
                    MetadataAge::Age { secs: known, .. } => secs > *known,
                    _ => true,
                };
                if older {
                    worst = MetadataAge::Age {
                        secs,
                        remote: remote.id.clone(),
                    };
                }
            }
        }
    }
    worst
}

impl MetadataAge {
    pub fn is_stale(&self) -> bool {
        match self {
            Self::NoRemotes => false,
            Self::Missing(_) => true,
            Self::Age { secs, .. } => *secs >= STALE_AFTER_SECS,
        }
    }

    /// The banner text, when the metadata is stale or missing or there is
    /// nothing to refresh.
    pub fn banner(&self) -> Option<String> {
        match self {
            Self::NoRemotes => Some(
                "No firmware remote that downloads metadata is enabled, so there is \
                 nothing to refresh"
                    .to_string(),
            ),
            Self::Missing(remote) => Some(format!(
                "Firmware metadata for \"{remote}\" has never been downloaded"
            )),
            Self::Age { secs, remote } if self.is_stale() => {
                let days = secs / STALE_AFTER_SECS;
                Some(format!(
                    "Firmware metadata for \"{remote}\" is {days} day{} old",
                    if days == 1 { "" } else { "s" }
                ))
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Refresh

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshPlan {
    /// The refresh button stays disabled, for this reason.
    Disabled(&'static str),
    /// Run `fwupdmgr refresh`, with `--force` only for stale/missing data.
    Run { force: bool },
}

/// What a click on Refresh may do. `age` is `None` until the first load.
pub fn refresh_plan(age: Option<&MetadataAge>, cooling_down: bool) -> RefreshPlan {
    match age {
        None => RefreshPlan::Disabled("Firmware metadata has not been read yet"),
        Some(MetadataAge::NoRemotes) => {
            RefreshPlan::Disabled("No enabled firmware remote can be refreshed")
        }
        Some(_) if cooling_down => RefreshPlan::Disabled("Firmware metadata was just refreshed"),
        Some(age) => RefreshPlan::Run {
            force: age.is_stale(),
        },
    }
}

/// The ids of enabled download remotes whose metadata time advanced from
/// `before` to `after` (a missing cache counts as time 0).
pub fn advanced_remotes(before: &[FwRemote], after: &[FwRemote]) -> Vec<String> {
    let effective = |t: u64| if t == u64::MAX { 0 } else { t };
    after
        .iter()
        .filter(|r| r.enabled && r.kind == REMOTE_KIND_DOWNLOAD)
        .filter(|r| {
            let old = before
                .iter()
                .find(|b| b.id == r.id)
                .map_or(0, |b| effective(b.modification_time));
            effective(r.modification_time) > old
        })
        .map(|r| r.id.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshKind {
    Refreshed,
    /// Nothing to download; not a failure.
    UpToDate,
    Failed,
}

/// The status line after `fwupdmgr refresh`. Success only if some remote's
/// metadata time advanced. Recent (not stale) metadata that fwupdmgr
/// declines to download again, by exit status 2 or by exiting 0, is
/// "already up to date", not an error.
pub fn refresh_outcome(
    advanced: &[String],
    was_stale: bool,
    result: &Result<(), String>,
) -> (String, RefreshKind) {
    let up_to_date = || {
        (
            "Metadata is already up to date.".to_string(),
            RefreshKind::UpToDate,
        )
    };
    match result {
        // fwupdmgr refreshes remotes one by one: some may have advanced
        // before another failed. Keep the error visible and no cooldown.
        Err(message) if !advanced.is_empty() && !message.starts_with("Nothing to do") => (
            format!(
                "Only part of the metadata refresh finished (refreshed: {}): {message}",
                advanced.join(", ")
            ),
            RefreshKind::Failed,
        ),
        _ if !advanced.is_empty() => (
            format!("Firmware metadata refreshed ({}).", advanced.join(", ")),
            RefreshKind::Refreshed,
        ),
        Err(message) if !was_stale && message.starts_with("Nothing to do") => up_to_date(),
        Err(message) => (message.clone(), RefreshKind::Failed),
        Ok(()) if !was_stale => up_to_date(),
        Ok(()) => (
            "The refresh finished but did not update any firmware metadata.".to_string(),
            RefreshKind::Failed,
        ),
    }
}

// ---------------------------------------------------------------------------
// Install gating

/// A system battery too low to flash firmware: both values valid
/// percentages and the level strictly below the threshold. fwupd reports 101
/// (invalid) on AC or when unknown, which never warns. Advisory: fwupd
/// enforces its own rule regardless.
pub fn battery_too_low(props: DaemonProps) -> bool {
    battery_shortfall(props).is_some()
}

fn battery_shortfall(props: DaemonProps) -> Option<(u32, u32)> {
    let (level, threshold) = (props.battery_level?, props.battery_threshold?);
    let valid = level <= 100 && threshold <= 100 && level != BATTERY_LEVEL_INVALID;
    (valid && level < threshold).then_some((level, threshold))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallBlock {
    NotUpdatable,
    Locked,
    /// fwupd says this device must install every intermediate release in
    /// order (`FWUPD_DEVICE_FLAG_INSTALL_ALL_RELEASES`). Caerus reviews and
    /// installs one release, and cannot show the whole sequence.
    SequentialReleases,
    NoRelease,
    InvalidId,
    /// The release has no checksum, so the cabinet cannot be pinned.
    NoChecksum,
    /// fwupd reports these `FWUPD_DEVICE_PROBLEM_*` bits.
    Problems(u64),
    BatteryLow {
        level: u32,
        threshold: u32,
    },
}

impl InstallBlock {
    pub fn message(self) -> String {
        match self {
            Self::NotUpdatable => "This device cannot be updated right now.".to_string(),
            Self::Locked => "This device is locked and cannot be updated.".to_string(),
            Self::SequentialReleases => "This device needs every intermediate firmware release \
                 installed in order. Caerus can only review a single release, so update it \
                 with fwupdmgr update."
                .to_string(),
            Self::NoRelease => "No update is available for this device.".to_string(),
            Self::InvalidId => {
                "This device has an identifier Caerus will not pass to fwupdmgr.".to_string()
            }
            Self::NoChecksum => {
                "fwupd gave no checksum for this release, so Caerus cannot pin the exact \
                 update package."
                    .to_string()
            }
            Self::Problems(bits) => {
                let reasons = problem_reasons(bits).join("; ");
                let mut text = format!("Cannot update right now: {reasons}.");
                if bits & (1 << 4 | 1 << 0 | 1 << 2) != 0 {
                    text.push_str(" Connect AC power.");
                }
                text
            }
            Self::BatteryLow { level, threshold } => format!(
                "Battery too low ({level}%, {threshold}% required): connect AC power before updating."
            ),
        }
    }
}

/// Why `device` may not be updated right now, if it may not. `has_release`
/// is whether fwupd offered an upgrade. Updatable-hidden alone (no plain
/// UPDATABLE flag) is not installable: `fwupdmgr` refuses it too.
pub fn install_block(
    device: &FwDevice,
    props: DaemonProps,
    has_release: bool,
) -> Option<InstallBlock> {
    if device.problems != 0 {
        return Some(InstallBlock::Problems(device.problems));
    }
    if !device.has(device_flags::UPDATABLE) {
        return Some(InstallBlock::NotUpdatable);
    }
    if device.has(device_flags::LOCKED) {
        return Some(InstallBlock::Locked);
    }
    if device.has(device_flags::INSTALL_ALL_RELEASES) {
        return Some(InstallBlock::SequentialReleases);
    }
    if !has_release {
        return Some(InstallBlock::NoRelease);
    }
    if !valid_device_id(&device.id) {
        return Some(InstallBlock::InvalidId);
    }
    if let Some((level, threshold)) = battery_shortfall(props) {
        return Some(InstallBlock::BatteryLow { level, threshold });
    }
    None
}

/// Another component of the same composite device that the reviewed
/// cabinet would also flash (fwupd asks about these itself, but
/// `--assume-yes` skips that question).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwAffected {
    pub id: String,
    pub name: String,
    pub from_version: String,
    pub to_version: String,
    pub affects_fde: bool,
}

/// Devices fwupd would consider for the same cabinet as `approved`: other
/// updatable devices with the same non-empty composite id
/// (fu-util.c `fu_util_prompt_warning_composite`).
pub fn composite_siblings<'a>(approved: &FwDevice, devices: &'a [FwDevice]) -> Vec<&'a FwDevice> {
    if approved.composite_id.is_empty() {
        return Vec::new();
    }
    devices
        .iter()
        .filter(|d| d.id != approved.id && d.composite_id == approved.composite_id)
        .filter(|d| d.has(device_flags::UPDATABLE))
        .collect()
}

/// Whether `sibling` would also be flashed by `release`: one of its
/// releases (`GetReleases`, downgrades included) is the same cabinet and
/// not its current version.
pub fn affected_by(
    release: &FwRelease,
    sibling: &FwDevice,
    sibling_releases: &[FwRelease],
) -> Option<FwAffected> {
    let hit = sibling_releases
        .iter()
        .find(|r| same_cabinet(release, r) && r.version != sibling.version)?;
    Some(FwAffected {
        id: sibling.id.clone(),
        name: sibling.name.clone(),
        from_version: sibling.version.clone(),
        to_version: hit.version.clone(),
        affects_fde: sibling.affects_fde(),
    })
}

/// Whether any other device sharing `device`'s non-empty composite id
/// affects disk encryption, listed as affected or not, updatable or not.
/// Caerus cannot see which components the cabinet really flashes (see
/// `fetch_affected`), so a composite sibling that touches encryption is
/// assumed to be flashed too: the recovery-key acknowledgment is required.
pub fn composite_fde_sibling(device: &FwDevice, devices: &[FwDevice]) -> bool {
    !device.composite_id.is_empty()
        && devices
            .iter()
            .any(|d| d.id != device.id && d.composite_id == device.composite_id && d.affects_fde())
}

/// Whether the install, with all the components it touches (`composite_fde`
/// is [`composite_fde_sibling`]), can replace disk-encryption secrets.
pub fn install_affects_fde(
    device: &FwDevice,
    affected: &[FwAffected],
    composite_fde: bool,
) -> bool {
    device.affects_fde() || composite_fde || affected.iter().any(|a| a.affects_fde)
}

/// Whether the consent dialog's confirm button may be pressed: installs
/// that affect disk encryption (on any component) need the recovery-key
/// acknowledgment, because `--assume-yes` skips fwupdmgr's own warning.
pub fn consent_complete(
    device: &FwDevice,
    affected: &[FwAffected],
    composite_fde: bool,
    recovery_key_acknowledged: bool,
) -> bool {
    !install_affects_fde(device, affected, composite_fde) || recovery_key_acknowledged
}

/// What the user reviewed and consented to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approved {
    pub device: FwDevice,
    pub release: FwRelease,
    pub affected: Vec<FwAffected>,
    /// [`composite_fde_sibling`] at review time.
    pub composite_fde: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionMatch {
    Same,
    Different,
    /// Differs only in a way this cannot judge (hex, mixed formats).
    Unsure,
}

/// `g_ascii_strtoll(text, &end, 10)`: leading ASCII whitespace, an optional
/// sign, decimal digits (saturating); returns the value and the unparsed
/// rest. Without digits the value is 0 and the rest is the whole input.
fn ascii_strtoll(text: &str) -> (i64, &str) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while bytes
        .get(i)
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
    {
        i += 1;
    }
    let negative = bytes.get(i) == Some(&b'-');
    if matches!(bytes.get(i), Some(b'-' | b'+')) {
        i += 1;
    }
    let digits_start = i;
    let mut value: i128 = 0;
    while let Some(d) = bytes.get(i).filter(|b| b.is_ascii_digit()) {
        value = (value * 10 + i128::from(d - b'0')).min(i128::from(i64::MAX) + 1);
        i += 1;
    }
    if i == digits_start {
        return (0, text);
    }
    let value = if negative { -value } else { value };
    (
        value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        &text[i..],
    )
}

/// fwupd's `fu_version_compare_char` / `_chunk` (libfwupdplugin, 2.0.20):
/// `~` sorts first, other bytes compare as signed chars.
fn chunk_order(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |c: Option<&u8>| match c {
        None => (1, 0),
        Some(b'~') => (0, 0),
        Some(c) => (1, i16::from(*c as i8)),
    };
    let (a, b) = (a.as_bytes(), b.as_bytes());
    for i in 0..=a.len().min(b.len()) {
        let order = key(a.get(i)).cmp(&key(b.get(i)));
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether fwupd's `fu_version_compare_safe` (what `fwupdmgr install <id>
/// <version>` uses for every version format except plain, which is an exact
/// string match) calls the two versions equal: dot-separated segments are
/// compared as integers (so `1.2`, `1.02` and `1.+2` are equal), then any
/// trailing text per segment. A missing segment is never equal (`1.2` and
/// `1.2.0` differ).
fn fwupd_dotted_equal(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (mut left, mut right) = (a.split('.'), b.split('.'));
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let ((vx, tx), (vy, ty)) = (ascii_strtoll(x), ascii_strtoll(y));
                if vx != vy
                    || ((!tx.is_empty() || !ty.is_empty())
                        && chunk_order(tx, ty) != std::cmp::Ordering::Equal)
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// An integer version as the hex format reads it (`0x0102`, `258`): fwupd
/// turns such a version into a dotted one before comparing.
fn integer_version(v: &str) -> Option<u64> {
    if v.contains('.') {
        return None;
    }
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

/// Version equality as `fwupdmgr install <id> <version>` may see it. The
/// daemon's device version format is not known here, so `Same` means equal
/// under fwupd's own dotted comparison (a superset of the plain format's
/// exact match) or under this stricter reading: dotted numbers equal after
/// dropping leading zeros and trailing `.0` parts. `Unsure` is anything that
/// could be equal under another format (hex integers vs. dotted spellings,
/// or equal once case and separators are ignored): refused by the callers.
pub fn version_match(a: &str, b: &str) -> VersionMatch {
    if a == b || fwupd_dotted_equal(a, b) {
        return VersionMatch::Same;
    }
    let numeric = |v: &str| {
        !v.is_empty()
            && v.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    };
    let key = |v: &str| -> Vec<String> {
        let lower = v.to_ascii_lowercase();
        let lower = lower.strip_prefix("0x").unwrap_or(&lower);
        let mut parts: Vec<String> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|p| !p.is_empty())
            .map(|p| {
                let t = p.trim_start_matches('0');
                if t.is_empty() { "0" } else { t }.to_string()
            })
            .collect();
        while parts.last().is_some_and(|p| p == "0") {
            parts.pop();
        }
        parts
    };
    let loosely_equal = key(a) == key(b);
    if numeric(a) && numeric(b) {
        return if loosely_equal {
            VersionMatch::Same
        } else {
            VersionMatch::Different
        };
    }
    // The hex format rewrites a non-dotted integer into a dotted version, so
    // it may equal a dotted spelling or another spelling of the same number.
    let may_convert = match (integer_version(a), integer_version(b)) {
        (Some(x), Some(y)) => x == y,
        (Some(_), None) => b.contains('.'),
        (None, Some(_)) => a.contains('.'),
        (None, None) => false,
    };
    if loosely_equal || may_convert {
        VersionMatch::Unsure
    } else {
        VersionMatch::Different
    }
}

/// Every release in `releases` whose version matches the approved one must
/// be the approved cabinet; versions that may match but cannot be judged
/// refuse too.
fn check_version_cabinets(approved: &FwRelease, releases: &[FwRelease]) -> Result<(), String> {
    let version = &approved.version;
    for r in releases {
        match version_match(version, &r.version) {
            VersionMatch::Different => {}
            VersionMatch::Same if same_cabinet(r, approved) => {}
            VersionMatch::Same => {
                return Err(format!(
                    "fwupd offers more than one different package for version {version}, so \
                     Caerus cannot be sure which one would be installed. Refresh and review again."
                ));
            }
            VersionMatch::Unsure => {
                return Err(format!(
                    "fwupd lists version {} that may be the same as {version}; Caerus cannot \
                     be sure which package would be installed.",
                    r.version
                ));
            }
        }
    }
    Ok(())
}

/// Checks fresh daemon data right before launching: the device must still
/// be installable, still offer exactly the reviewed cabinet (same
/// checksum) and no other cabinet of that version, and the set of other
/// components it flashes must be unchanged. `fresh_affected` and
/// `fresh_composite_fde` are computed from the fresh device list. `releases` are the upgrades still offered;
/// `all_releases` is `GetReleases` (downgrades, other branches and remotes
/// included), which is what `fwupdmgr install <id> <version>` resolves the
/// version against.
pub fn revalidate_install(
    approved: &Approved,
    fresh: Option<&FwDevice>,
    releases: &[FwRelease],
    all_releases: &[FwRelease],
    fresh_affected: &[FwAffected],
    fresh_composite_fde: bool,
    props: DaemonProps,
) -> Result<(), String> {
    let name = &approved.device.name;
    let Some(fresh) = fresh else {
        return Err(format!("{name} is no longer listed by fwupd."));
    };
    if fresh.version != approved.device.version {
        return Err(format!(
            "{} changed from version {} to {} while you were deciding; review it again.",
            fresh.name, approved.device.version, fresh.version
        ));
    }
    if fresh.composite_id != approved.device.composite_id {
        return Err("The composite device this belongs to changed; review it again.".to_string());
    }
    if fresh.affects_fde() != approved.device.affects_fde() {
        return Err(
            "The disk encryption impact of this update changed; review it again.".to_string(),
        );
    }
    if fresh_composite_fde != approved.composite_fde {
        return Err(
            "The disk encryption impact of the composite device changed; review it again."
                .to_string(),
        );
    }
    if let Some(block) = install_block(fresh, props, !releases.is_empty()) {
        return Err(block.message());
    }
    let version = &approved.release.version;
    if approved.release.checksums.is_empty() {
        return Err(InstallBlock::NoChecksum.message());
    }
    let same_version: Vec<&FwRelease> = releases.iter().filter(|r| &r.version == version).collect();
    if !same_version
        .iter()
        .any(|r| same_cabinet(r, &approved.release))
    {
        return Err(format!(
            "fwupd no longer offers the reviewed package for version {version} of {}; \
             review the available releases again.",
            fresh.name
        ));
    }
    check_version_cabinets(&approved.release, releases)?;
    check_version_cabinets(&approved.release, all_releases)?;
    let mut was = approved.affected.clone();
    let mut now = fresh_affected.to_vec();
    was.sort_by(|a, b| a.id.cmp(&b.id));
    now.sort_by(|a, b| a.id.cmp(&b.id));
    if was != now {
        return Err(
            "The other components this update applies to changed; review it again.".to_string(),
        );
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The device reports exactly the approved version.
    Updated(String),
    /// Staged: it finishes after a restart (or shutdown).
    Pending,
    /// The device is not listed any more (it may have re-enumerated).
    DeviceGone,
    /// The result could not be confirmed (no version reported).
    Unverified(String),
    NotApplied(String),
}

/// What really happened after `fwupdmgr` exited 0, from a fresh read of the
/// device: "updated" only if the version now equals the approved one,
/// "staged" only if the update state became pending/needs-reboot during
/// this operation (`before` is the state read right before launching; a
/// flag that was already set proves nothing). `output_tail` is the last
/// lines of fwupdmgr's output.
pub fn verify_install(
    before: &FwDevice,
    after: Option<&FwDevice>,
    approved_version: &str,
    output_tail: &str,
) -> InstallOutcome {
    let Some(after) = after else {
        return InstallOutcome::DeviceGone;
    };
    if after.version.trim().is_empty() {
        return InstallOutcome::Unverified(
            "fwupdmgr finished, but the device reports no version, so the result could not \
             be verified."
                .to_string(),
        );
    }
    // Strict string equality is deliberate: a false "not verified" is the
    // safe direction, a false "updated" is not.
    if after.version == approved_version {
        return InstallOutcome::Updated(after.version.clone());
    }
    let staged_now = matches!(
        after.update_state,
        update_state::PENDING | update_state::NEEDS_REBOOT
    );
    if staged_now && after.update_state != before.update_state {
        return InstallOutcome::Pending;
    }
    let reason = [after.update_error.trim(), output_tail.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("no reason was given");
    InstallOutcome::NotApplied(format!(
        "The update was not applied: the device is at version {}, not {approved_version}. \
         fwupdmgr said: {reason}",
        after.version
    ))
}

/// The last `count` non-empty lines, joined for a one-line status.
pub fn tail_lines(lines: &[String], count: usize) -> String {
    let mut tail: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .rev()
        .take(count)
        .collect();
    tail.reverse();
    tail.join(" / ")
}

// ---------------------------------------------------------------------------
// Service state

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

// ---------------------------------------------------------------------------
// fwupdmgr

/// Device ids are hex digests; anything that could be read as an option or
/// carry odd characters is refused before reaching a command line.
pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A firmware version as fwupd reports it (`1.2.3`, `0x0102`, `1.2-rc1+b3`):
/// printable ASCII without spaces, never an option.
pub fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && !version.starts_with('-')
        && version.bytes().all(|b| b.is_ascii_graphic())
}

/// `fwupdmgr refresh [--force]`, only ever started by a click. `--force`
/// only when the metadata is stale or missing (see `refresh_plan`). No
/// `--assume-yes`: fwupdmgr asks before enabling a remote, and that
/// decision must not be made for the user.
pub fn refresh_args(force: bool) -> Vec<String> {
    let mut args = vec!["refresh".to_string()];
    if force {
        args.push("--force".to_string());
    }
    args
}

/// `fwupdmgr install <id> <version> --assume-yes --no-reboot-check`: installs
/// exactly the reviewed release (fu-util.c `fu_util_install` looks the
/// version up among the device's releases). The consent dialog has already
/// asked, including the disk-encryption acknowledgment that `--assume-yes`
/// would otherwise skip; the reboot prompt is replaced by our own notice.
///
/// Known limit: this names the release by version, so `fwupdmgr` resolves
/// the cabinet again itself (`fu_util_get_release_for_device_version`: the
/// first `GetReleases` entry whose version compares equal). `revalidate_install`
/// narrows that to "no other cabinet can match" right before launching, but a
/// metadata refresh between that check and fwupdmgr's own lookup cannot be
/// excluded. Closing it needs `fwupdmgr install <file> <device-id>` with a
/// cabinet Caerus downloaded and checksummed itself, which means rebuilding
/// libfwupd's download (`fwupd_remote_build_firmware_uri` mirror/base-URI
/// rules, local and directory remotes, Passim) without libfwupd; that is
/// deliberately not done here.
pub fn install_args(device_id: &str, version: &str) -> Option<Vec<String>> {
    (valid_device_id(device_id) && valid_version(version)).then(|| {
        vec![
            "install".to_string(),
            device_id.to_string(),
            version.to_string(),
            "--assume-yes".to_string(),
            "--no-reboot-check".to_string(),
        ]
    })
}

pub fn find_fwupdmgr(path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join("fwupdmgr"))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn fwupdmgr_from_env() -> Option<PathBuf> {
    find_fwupdmgr(&std::env::var_os("PATH")?)
}

/// One output line made safe for a text view: the part after the last
/// carriage return (a progress redraw), ANSI escape sequences and other
/// control characters removed.
pub fn clean_log_line(raw: &str) -> String {
    let visible = raw.rsplit('\r').find(|s| !s.is_empty()).unwrap_or("");
    let mut out = String::with_capacity(visible.len());
    let mut chars = visible.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    // CSI: parameters and intermediates, then a final byte.
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: up to BEL or ST.
                    while let Some(next) = chars.next() {
                        if next == '\u{7}'
                            || (next == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                        {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Splits a byte stream into lines at `\n`, cutting over-long lines at
/// `MAX_LINE` so one endless line cannot grow without bound.
#[derive(Default)]
pub struct LineSplitter {
    pending: Vec<u8>,
}

const MAX_LINE: usize = 8192;

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                lines.push(self.take());
            } else {
                self.pending.push(byte);
                if self.pending.len() >= MAX_LINE {
                    lines.push(self.take());
                }
            }
        }
        lines
    }

    pub fn finish(&mut self) -> Option<String> {
        (!self.pending.is_empty()).then(|| self.take())
    }

    fn take(&mut self) -> String {
        let line = clean_log_line(&String::from_utf8_lossy(&self.pending));
        self.pending.clear();
        line
    }
}

/// Plain-language result of a finished `fwupdmgr` run.
pub fn describe_exit(code: Option<i32>, timed_out: bool) -> Result<(), String> {
    if timed_out {
        return Err("fwupdmgr did not finish in time and was stopped".to_string());
    }
    match code {
        Some(0) => Ok(()),
        Some(2) => Err("Nothing to do: fwupd reports no update or no newer metadata".to_string()),
        Some(code) => Err(format!(
            "fwupdmgr failed (exit status {code}); see the details below"
        )),
        None => Err("fwupdmgr was stopped by a signal".to_string()),
    }
}

/// Private scratch directories for tests: created atomically with mode 0700
/// (so one that already exists, e.g. planted by another user at a guessable
/// name, makes creation fail and the next name is tried) and removed on drop.
#[cfg(test)]
pub(crate) mod test_support {
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    pub struct PrivateDir(PathBuf);

    impl PrivateDir {
        pub fn new(tag: &str) -> Self {
            for _ in 0..100 {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos());
                let path = std::env::temp_dir().join(format!(
                    "caerus-{tag}-{}-{nanos:x}-{}",
                    std::process::id(),
                    COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => panic!("cannot create {}: {e}", path.display()),
                }
            }
            panic!("no free private temp directory name");
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for PrivateDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glib::prelude::ToVariant;

    fn dict(entries: &[(&str, glib::Variant)]) -> glib::Variant {
        let dict = glib::VariantDict::new(None);
        for (key, value) in entries {
            dict.insert_value(key, value);
        }
        dict.end()
    }

    fn list(dicts: &[glib::Variant]) -> glib::Variant {
        let list = glib::Variant::array_from_iter_with_type(
            glib::VariantTy::VARDICT,
            dicts.iter().cloned(),
        );
        glib::Variant::tuple_from_iter([list])
    }

    #[test]
    fn parses_a_device() {
        let device = parse_device(&dict(&[
            ("DeviceId", "abc123".to_variant()),
            ("Name", "ThinkPad BIOS".to_variant()),
            ("Vendor", "Lenovo".to_variant()),
            ("Version", "1.2.3".to_variant()),
            ("Summary", "System firmware".to_variant()),
            ("Flags", ((1u64 << 1) | (1 << 3)).to_variant()),
            ("Guid", vec!["a".to_string()].to_variant()),
        ]))
        .unwrap();
        assert_eq!(device.id, "abc123");
        assert_eq!(device.vendor, "Lenovo");
        assert!(device.is_updatable());
        assert_eq!(device.flag_labels(), ["Updatable", "Requires AC power"]);
    }

    #[test]
    fn device_parsing_is_tolerant() {
        // No id: dropped. Wrong types: skipped. Missing name: placeholder.
        assert!(parse_device(&dict(&[("Name", "x".to_variant())])).is_none());
        assert!(parse_device(&dict(&[("DeviceId", 5u32.to_variant())])).is_none());
        assert!(parse_device(&"not a dict".to_variant()).is_none());
        let device = parse_device(&dict(&[
            ("DeviceId", "id".to_variant()),
            ("Name", true.to_variant()),
            ("Version", 7u32.to_variant()),
            ("Flags", "many".to_variant()),
        ]))
        .unwrap();
        assert_eq!(device.name, "Unknown device");
        assert_eq!(device.version, "");
        assert_eq!(device.flags, 0);
        assert!(!device.is_updatable());
    }

    #[test]
    fn flags_accept_other_integer_widths() {
        let device = |flags: glib::Variant| {
            parse_device(&dict(&[("DeviceId", "i".to_variant()), ("Flags", flags)])).unwrap()
        };
        assert!(device(2u32.to_variant()).is_updatable());
        assert!(device(2i64.to_variant()).is_updatable());
        assert!(!device((-1i64).to_variant()).is_updatable());
        assert!(device((1u64 << 37).to_variant()).is_updatable());
    }

    #[test]
    fn parses_device_lists_skipping_bad_entries() {
        let reply = list(&[
            dict(&[("DeviceId", "a".to_variant())]),
            dict(&[("Name", "no id".to_variant())]),
            dict(&[("DeviceId", "b".to_variant())]),
        ]);
        let ids: Vec<_> = parse_devices(&reply).into_iter().map(|d| d.id).collect();
        assert_eq!(ids, ["a", "b"]);
        // The unwrapped array and garbage replies do not panic.
        assert_eq!(parse_devices(&reply.child_value(0)).len(), 2);
        assert!(parse_devices(&"x".to_variant()).is_empty());
        assert!(parse_devices(&glib::Variant::tuple_from_iter(["x".to_variant()])).is_empty());
        assert!(parse_devices(&().to_variant()).is_empty());
    }

    #[test]
    fn parses_releases_and_remotes() {
        let reply = list(&[
            dict(&[
                ("Version", "2.0".to_variant()),
                ("Summary", "Fixes".to_variant()),
                ("DetailsUrl", "https://fwupd.org/lvfs/x".to_variant()),
                ("RemoteId", "lvfs".to_variant()),
                ("Size", 10u64.to_variant()),
            ]),
            dict(&[("Summary", "no version".to_variant())]),
        ]);
        let releases = parse_releases(&reply);
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].version, "2.0");
        assert_eq!(releases[0].details_url, "https://fwupd.org/lvfs/x");

        let remotes = parse_remotes(&list(&[
            dict(&[
                ("RemoteId", "lvfs".to_variant()),
                ("Enabled", true.to_variant()),
                ("Type", 1u32.to_variant()),
                ("ModificationTime", 1000u64.to_variant()),
            ]),
            dict(&[
                ("RemoteId", "bad".to_variant()),
                ("Enabled", "yes".to_variant()),
            ]),
            dict(&[("Enabled", true.to_variant())]),
        ]));
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].modification_time, 1000);
        assert!(!remotes[1].enabled);
    }

    #[test]
    fn daemon_properties_tolerate_absence_and_wrong_types() {
        let present = dict(&[
            ("BatteryLevel", 20u32.to_variant()),
            ("BatteryThreshold", 50u32.to_variant()),
        ]);
        let lookup = |d: &glib::Variant| {
            let d = glib::VariantDict::new(Some(d));
            daemon_props(move |key| d.lookup_value(key, None))
        };
        assert_eq!(
            lookup(&present),
            DaemonProps {
                battery_level: Some(20),
                battery_threshold: Some(50)
            }
        );
        assert_eq!(lookup(&dict(&[])), DaemonProps::default());
        let wrong = dict(&[("BatteryLevel", true.to_variant())]);
        assert_eq!(lookup(&wrong), DaemonProps::default());
    }

    #[test]
    fn probe_needs_an_owner_or_an_activatable_name() {
        let owner = |b: bool| (b,).to_variant();
        let names =
            |n: &[&str]| (n.iter().map(ToString::to_string).collect::<Vec<_>>(),).to_variant();
        assert!(fwupd_listed(Some(&owner(true)), Some(&names(&[]))));
        assert!(fwupd_listed(
            Some(&owner(false)),
            Some(&names(&["org.freedesktop.fwupd"]))
        ));
        assert!(!fwupd_listed(
            Some(&owner(false)),
            Some(&names(&["org.other"]))
        ));
        assert!(!fwupd_listed(None, None));
        assert!(!fwupd_listed(
            Some(&"junk".to_variant()),
            Some(&1u32.to_variant())
        ));
    }

    #[test]
    fn nothing_to_do_is_not_an_error() {
        assert!(is_no_upgrades_error("org.freedesktop.fwupd.NothingToDo"));
        // A vanished device is an error, not an empty answer.
        assert!(!is_no_upgrades_error("org.freedesktop.fwupd.NotFound"));
        assert!(!is_no_upgrades_error("org.freedesktop.fwupd.Internal"));
    }

    #[test]
    fn parses_problems_and_update_state() {
        let device = parse_device(&dict(&[
            ("DeviceId", "id".to_variant()),
            ("Problems", ((1u64 << 4) | (1 << 5)).to_variant()),
            ("UpdateState", 3u32.to_variant()),
            ("UpdateError", "battery".to_variant()),
            ("Flags", ((1u64 << 37) | (1 << 45)).to_variant()),
        ]))
        .unwrap();
        assert_eq!(device.problems, (1 << 4) | (1 << 5));
        assert_eq!(device.update_state, update_state::FAILED);
        assert_eq!(device.update_error, "battery");
        assert!(device.affects_fde());
        assert!(device.flag_labels().contains(&"Affects disk encryption"));
        assert_eq!(device.last_update_failure(), Some("battery"));
        assert_eq!(self::device(0).last_update_failure(), None);
        // Wrong types fall back to nothing.
        let odd = parse_device(&dict(&[
            ("DeviceId", "id".to_variant()),
            ("Problems", "x".to_variant()),
            ("UpdateState", true.to_variant()),
            ("UpdateError", 4u32.to_variant()),
        ]))
        .unwrap();
        assert_eq!((odd.problems, odd.update_state), (0, 0));
        assert_eq!(odd.update_error, "");
    }

    #[test]
    fn problem_bits_have_reasons() {
        assert!(problem_reasons(0).is_empty());
        assert_eq!(
            problem_reasons((1 << 4) | (1 << 5)),
            ["AC power is required", "the laptop lid is closed"]
        );
        assert_eq!(problem_reasons(1 << 10), ["the device is in use"]);
        assert_eq!(problem_reasons(1 << 40), ["fwupd reports another problem"]);
        assert_eq!(problem_reasons((1 << 0) | (1 << 40)).len(), 2);
        // Every defined bit is distinct and has text.
        let mut seen = 0u64;
        for (bit, text) in PROBLEMS {
            assert_eq!(seen & bit, 0);
            assert!(!text.is_empty());
            seen |= bit;
        }
    }

    #[test]
    fn nothing_to_do_means_no_devices() {
        assert!(is_nothing_to_do("org.freedesktop.fwupd.NothingToDo"));
        assert!(!is_nothing_to_do("org.freedesktop.fwupd.NotFound"));
        assert!(!is_nothing_to_do(
            "org.freedesktop.DBus.Error.ServiceUnknown"
        ));
    }

    fn remote(id: &str, enabled: bool, kind: u32, mtime: u64) -> FwRemote {
        FwRemote {
            id: id.into(),
            enabled,
            kind,
            modification_time: mtime,
        }
    }

    #[test]
    fn metadata_age_is_the_worst_enabled_download_remote() {
        let day = STALE_AFTER_SECS;
        let now = 10 * day;
        assert_eq!(metadata_age(&[], now), MetadataAge::NoRemotes);
        // Local and disabled remotes do not count, even when missing.
        assert_eq!(
            metadata_age(
                &[remote("l", true, 2, 0), remote("d", false, 1, u64::MAX)],
                now
            ),
            MetadataAge::NoRemotes
        );
        // Mixed ages: the stalest one is reported.
        assert_eq!(
            metadata_age(
                &[
                    remote("a", true, 1, now - 50),
                    remote("b", true, 1, now - 100)
                ],
                now
            ),
            MetadataAge::Age {
                secs: 100,
                remote: "b".into()
            }
        );
        assert_eq!(
            metadata_age(
                &[
                    remote("b", true, 1, now - 100),
                    remote("a", true, 1, now - 50)
                ],
                now
            ),
            MetadataAge::Age {
                secs: 100,
                remote: "b".into()
            }
        );
    }

    #[test]
    fn missing_metadata_never_looks_fresh() {
        let now = 10 * STALE_AFTER_SECS;
        // fwupd's missing-cache sentinel and 0 are both "never".
        for mtime in [u64::MAX, 0, now + 1] {
            let age = metadata_age(&[remote("lvfs", true, 1, mtime)], now);
            assert_eq!(age, MetadataAge::Missing("lvfs".into()), "{mtime}");
            assert!(age.is_stale());
            assert!(age.banner().unwrap().contains("never been downloaded"));
        }
        // One fresh and one missing remote: missing wins, in either order.
        let fresh = remote("fresh", true, 1, now - 5);
        let missing = remote("gone", true, 1, u64::MAX);
        for remotes in [[fresh.clone(), missing.clone()], [missing, fresh]] {
            assert_eq!(
                metadata_age(&remotes, now),
                MetadataAge::Missing("gone".into())
            );
        }
    }

    #[test]
    fn stale_banner_counts_days() {
        let day = STALE_AFTER_SECS;
        let age = |secs| MetadataAge::Age {
            secs,
            remote: "lvfs".into(),
        };
        assert_eq!(age(day - 1).banner(), None);
        assert!(!age(day - 1).is_stale());
        assert!(MetadataAge::NoRemotes.banner().is_some());
        assert_eq!(
            age(day).banner().as_deref(),
            Some("Firmware metadata for \"lvfs\" is 1 day old")
        );
        assert_eq!(
            age(3 * day + 5).banner().as_deref(),
            Some("Firmware metadata for \"lvfs\" is 3 days old")
        );
    }

    fn device(flags: u64) -> FwDevice {
        FwDevice {
            id: "abc".into(),
            name: "d".into(),
            version: "1.0".into(),
            flags,
            ..FwDevice::default()
        }
    }

    fn props(level: u32, threshold: u32) -> DaemonProps {
        DaemonProps {
            battery_level: Some(level),
            battery_threshold: Some(threshold),
        }
    }

    #[test]
    fn battery_gate_needs_valid_values_below_threshold() {
        assert!(!battery_too_low(DaemonProps::default()));
        assert!(battery_too_low(props(20, 50)));
        assert!(battery_too_low(props(0, 1)));
        assert!(!battery_too_low(props(50, 50)));
        assert!(!battery_too_low(props(80, 50)));
        // 101 means unknown or on AC; out-of-range values never warn.
        assert!(!battery_too_low(props(101, 50)));
        assert!(!battery_too_low(props(20, 101)));
        assert!(!battery_too_low(props(20, 200)));
        assert!(!battery_too_low(DaemonProps {
            battery_level: Some(5),
            ..DaemonProps::default()
        }));
    }

    #[test]
    fn install_is_gated() {
        let ok = device(device_flags::UPDATABLE);
        let none = DaemonProps::default();
        assert_eq!(install_block(&ok, none, true), None);
        assert_eq!(
            install_block(&ok, none, false),
            Some(InstallBlock::NoRelease)
        );
        assert_eq!(
            install_block(&device(device_flags::INTERNAL), none, true),
            Some(InstallBlock::NotUpdatable)
        );
        assert_eq!(
            install_block(
                &device(device_flags::UPDATABLE | device_flags::LOCKED),
                none,
                true
            ),
            Some(InstallBlock::Locked)
        );
        // A device that must install every intermediate release is not
        // offered a single-release confirmation.
        assert_eq!(
            install_block(
                &device(device_flags::UPDATABLE | device_flags::INSTALL_ALL_RELEASES),
                none,
                true
            ),
            Some(InstallBlock::SequentialReleases)
        );
        assert_eq!(
            install_block(&ok, props(10, 30), true),
            Some(InstallBlock::BatteryLow {
                level: 10,
                threshold: 30
            })
        );
        assert_eq!(install_block(&ok, props(101, 30), true), None);
        let mut odd = ok.clone();
        odd.id = "--force".into();
        assert_eq!(
            install_block(&odd, none, true),
            Some(InstallBlock::InvalidId)
        );
    }

    #[test]
    fn device_problems_and_hidden_updates_block_installs() {
        let none = DaemonProps::default();
        // fwupd marks a device with a problem updatable-hidden.
        let mut hidden = device(device_flags::UPDATABLE_HIDDEN | device_flags::REQUIRE_AC);
        hidden.problems = 1 << 4;
        let block = install_block(&hidden, none, true).unwrap();
        assert_eq!(block, InstallBlock::Problems(1 << 4));
        assert!(block.message().contains("AC power is required"));
        // Hidden without a stated problem is still not installable.
        let hidden_only = device(device_flags::UPDATABLE_HIDDEN);
        assert_eq!(
            install_block(&hidden_only, none, true),
            Some(InstallBlock::NotUpdatable)
        );
        // Each blocking problem blocks, even with UPDATABLE still set.
        for (bit, _) in PROBLEMS {
            let mut d = device(device_flags::UPDATABLE);
            d.problems = bit;
            assert_eq!(
                install_block(&d, none, true),
                Some(InstallBlock::Problems(bit))
            );
        }
        let mut lid = device(device_flags::UPDATABLE);
        lid.problems = 1 << 5;
        assert!(install_block(&lid, none, true)
            .unwrap()
            .message()
            .contains("lid"));
    }

    #[test]
    fn a_composite_sibling_that_affects_fde_needs_the_acknowledgment() {
        let mk = |id: &str, composite: &str, flags: u64| FwDevice {
            id: id.into(),
            composite_id: composite.into(),
            flags,
            ..device(flags)
        };
        let me = mk("me", "dock", device_flags::UPDATABLE);
        let fde = device_flags::AFFECTS_FDE;
        let devices = [
            me.clone(),
            mk("other-dock", "other", fde),
            mk("plain", "dock", device_flags::UPDATABLE),
        ];
        assert!(!composite_fde_sibling(&me, &devices));
        // Even a sibling that is not updatable (and so never listed as
        // affected) counts.
        let mut devices = devices.to_vec();
        devices.push(mk("hub", "dock", fde));
        assert!(composite_fde_sibling(&me, &devices));
        assert!(!consent_complete(&me, &[], true, false));
        assert!(consent_complete(&me, &[], true, true));
        assert!(install_affects_fde(&me, &[], true));
        // No composite id: nothing is shared, even with other id-less devices.
        let lone = mk("lone", "", device_flags::UPDATABLE);
        devices.push(mk("x", "", fde));
        assert!(!composite_fde_sibling(&lone, &devices));
        // A device is not its own sibling.
        let own = mk("own", "dock", fde);
        assert!(!composite_fde_sibling(&own, std::slice::from_ref(&own)));
    }

    #[test]
    fn a_changed_composite_fde_impact_is_refused_before_launch() {
        let device0 = device(device_flags::UPDATABLE);
        let mut approved = approve(&device0, "2.0");
        let rel = [release("2.0")];
        let none = DaemonProps::default();
        let check = |a: &Approved, now: bool| {
            revalidate_install(a, Some(&device0), &rel, &rel, &[], now, none)
        };
        assert!(check(&approved, false).is_ok());
        assert!(check(&approved, true).unwrap_err().contains("composite"));
        approved.composite_fde = true;
        assert!(check(&approved, true).is_ok());
        assert!(check(&approved, false).is_err());
    }

    #[test]
    fn disk_encryption_needs_an_acknowledgment() {
        let plain = device(device_flags::UPDATABLE);
        let fde = device(device_flags::UPDATABLE | device_flags::AFFECTS_FDE);
        assert!(consent_complete(&plain, &[], false, false));
        assert!(consent_complete(&plain, &[], false, true));
        assert!(!consent_complete(&fde, &[], false, false));
        assert!(consent_complete(&fde, &[], false, true));
        // Any affected component needs it too.
        let hub = FwAffected {
            affects_fde: true,
            ..affected("hub")
        };
        assert!(!consent_complete(
            &plain,
            &[affected("x"), hub.clone()],
            false,
            false
        ));
        assert!(consent_complete(&plain, &[affected("x"), hub], false, true));
        assert!(consent_complete(&plain, &[affected("x")], false, false));
    }

    fn affected(id: &str) -> FwAffected {
        FwAffected {
            id: id.into(),
            name: id.into(),
            from_version: "1".into(),
            to_version: "2".into(),
            affects_fde: false,
        }
    }

    fn release(version: &str) -> FwRelease {
        FwRelease {
            version: version.into(),
            checksums: vec![format!("sum-{version}")],
            ..FwRelease::default()
        }
    }

    fn release_with(version: &str, sum: &str) -> FwRelease {
        FwRelease {
            version: version.into(),
            checksums: vec![sum.into()],
            ..FwRelease::default()
        }
    }

    fn approve(device: &FwDevice, version: &str) -> Approved {
        Approved {
            device: device.clone(),
            release: release(version),
            affected: Vec::new(),
            composite_fde: false,
        }
    }

    #[test]
    fn checksums_and_composite_ids_are_parsed() {
        assert_eq!(parse_checksums("AB12, cd34,,"), ["ab12", "cd34"]);
        assert!(parse_checksums("").is_empty());
        let rel = parse_release(&dict(&[
            ("Version", "1".to_variant()),
            ("Checksum", "AA,bb".to_variant()),
        ]))
        .unwrap();
        assert_eq!(rel.checksums, ["aa", "bb"]);
        assert!(same_cabinet(&rel, &release_with("9", "bb")));
        assert!(!same_cabinet(&rel, &release_with("1", "cc")));
        assert!(!same_cabinet(&FwRelease::default(), &FwRelease::default()));
        let dev = parse_device(&dict(&[
            ("DeviceId", "d".to_variant()),
            ("CompositeId", "dock1".to_variant()),
        ]))
        .unwrap();
        assert_eq!(dev.composite_id, "dock1");
    }

    #[test]
    fn composite_siblings_share_a_composite_id_and_are_updatable() {
        let mk = |id: &str, composite: &str, flags: u64| FwDevice {
            id: id.into(),
            composite_id: composite.into(),
            flags,
            ..FwDevice::default()
        };
        let upd = device_flags::UPDATABLE;
        let me = mk("a", "dock", upd);
        let devices = [
            me.clone(),
            mk("b", "dock", upd),
            mk("c", "dock", 0),
            mk("d", "other", upd),
            mk("e", "", upd),
        ];
        let ids: Vec<_> = composite_siblings(&me, &devices)
            .iter()
            .map(|d| d.id.clone())
            .collect();
        assert_eq!(ids, ["b"]);
        // No composite id: no siblings, even if others have none either.
        let lone = mk("e", "", upd);
        assert!(composite_siblings(&lone, &devices).is_empty());
    }

    #[test]
    fn a_sibling_is_affected_by_the_same_cabinet_at_another_version() {
        let sibling = FwDevice {
            id: "hub".into(),
            name: "Hub".into(),
            version: "1.0".into(),
            flags: device_flags::UPDATABLE | device_flags::AFFECTS_FDE,
            ..FwDevice::default()
        };
        let cabinet = release_with("2.0", "same");
        let hit = affected_by(
            &cabinet,
            &sibling,
            &[release_with("0.9", "other"), release_with("1.5", "same")],
        )
        .unwrap();
        assert_eq!(hit.to_version, "1.5");
        assert_eq!(hit.from_version, "1.0");
        assert!(hit.affects_fde);
        // Same cabinet but already at that version: fwupd skips it.
        assert!(affected_by(&cabinet, &sibling, &[release_with("1.0", "same")]).is_none());
        assert!(affected_by(&cabinet, &sibling, &[release_with("3", "x")]).is_none());
        assert!(affected_by(&cabinet, &sibling, &[]).is_none());
    }

    #[test]
    fn revalidation_requires_the_exact_reviewed_release() {
        let device0 = device(device_flags::UPDATABLE);
        let approved = approve(&device0, "2.0");
        let none = DaemonProps::default();
        let releases = [release("2.0"), release("1.5")];
        let check = |fresh: Option<&FwDevice>, version: &str, releases: &[FwRelease], p| {
            revalidate_install(
                &approve(&device0, version),
                fresh,
                releases,
                releases,
                &[],
                false,
                p,
            )
        };
        assert!(revalidate_install(
            &approved,
            Some(&device0),
            &releases,
            &releases,
            &[],
            false,
            none
        )
        .is_ok());
        let fresh = Some(&device0);
        // An older approved release is fine as long as it is still offered.
        assert!(check(fresh, "1.5", &releases, none).is_ok());
        // A newer release appeared: the approved one is still exact.
        assert!(check(fresh, "2.0", &[release("3.0"), release("2.0")], none).is_ok());
        // The approved release is gone.
        assert!(check(fresh, "2.0", &[release("3.0")], none)
            .unwrap_err()
            .contains("no longer offers the reviewed package for version 2.0"));
        assert!(check(fresh, "2.0", &[], none).is_err());
        assert!(check(None, "2.0", &releases, none)
            .unwrap_err()
            .contains("no longer listed"));
        // Device changed underneath.
        let mut changed = device0.clone();
        changed.version = "1.1".into();
        assert!(check(Some(&changed), "2.0", &releases, none).is_err());
        let mut fde = device0.clone();
        fde.flags |= device_flags::AFFECTS_FDE;
        assert!(check(Some(&fde), "2.0", &releases, none).is_err());
        // Newly blocked: problem or low battery.
        let mut blocked = device0.clone();
        blocked.problems = 1 << 4;
        assert!(check(Some(&blocked), "2.0", &releases, none).is_err());
        assert!(check(fresh, "2.0", &releases, props(5, 30)).is_err());
    }

    #[test]
    fn the_same_version_with_another_checksum_is_refused() {
        let device0 = device(device_flags::UPDATABLE);
        let approved = approve(&device0, "2.0");
        let none = DaemonProps::default();
        let check = |releases: &[FwRelease]| {
            revalidate_install(
                &approved,
                Some(&device0),
                releases,
                releases,
                &[],
                false,
                none,
            )
        };
        // A different cabinet replaced the reviewed one.
        let swapped = [release_with("2.0", "evil")];
        assert!(check(&swapped).unwrap_err().contains("no longer offers"));
        // Two cabinets with that version: fwupdmgr could pick either.
        let both = [release_with("2.0", "evil"), release("2.0")];
        assert!(check(&both)
            .unwrap_err()
            .contains("more than one different"));
        // The same cabinet listed from two remotes is fine.
        assert!(check(&[release("2.0"), release("2.0")]).is_ok());
        // A release without a checksum cannot be pinned.
        let mut unpinned = approved.clone();
        unpinned.release.checksums.clear();
        assert!(revalidate_install(
            &unpinned,
            Some(&device0),
            &[release("2.0")],
            &[],
            &[],
            false,
            none
        )
        .unwrap_err()
        .contains("no checksum"));
    }

    #[test]
    fn versions_are_compared_conservatively() {
        use VersionMatch::*;
        assert_eq!(version_match("1.2", "1.2"), Same);
        assert_eq!(version_match("1.2", "1.2.0"), Same);
        assert_eq!(version_match("01.2", "1.2.0.0"), Same);
        assert_eq!(version_match("1.2", "1.20"), Different);
        assert_eq!(version_match("1.2", "1.2.1"), Different);
        assert_eq!(version_match("1.10", "1.1"), Different);
        assert_eq!(version_match("0x0102", "0x0103"), Different);
        assert_eq!(version_match("0x0102", "0x102"), Unsure);
        assert_eq!(version_match("1.2-rc1", "1.2.rc1"), Unsure);
        assert_eq!(version_match("1.2.0", "1.2-rc1"), Different);
        // fwupd reads each dotted segment as an integer.
        assert_eq!(version_match("1.2", "1.+2"), Same);
        assert_eq!(version_match("1.2", "1. 2"), Same);
        assert_eq!(version_match("1.2", "1.02"), Same);
        assert_eq!(version_match("1.2a", "1.2b"), Different);
        assert_eq!(version_match("1.2~rc", "1.2"), Different);
        // An integer version may be rewritten as a dotted one (hex format).
        assert_eq!(version_match("0x0102", "0.1.2"), Unsure);
        assert_eq!(version_match("258", "0x102"), Unsure);
        assert_eq!(version_match("0x0102", "1.5"), Unsure);
    }

    #[test]
    fn dotted_spellings_of_one_version_need_the_same_cabinet() {
        let device0 = device(device_flags::UPDATABLE);
        let approved = approve(&device0, "1.2");
        let offered = [release("1.2")];
        let check = |all: &[FwRelease]| {
            revalidate_install(
                &approved,
                Some(&device0),
                &offered,
                all,
                &[],
                false,
                DaemonProps::default(),
            )
        };
        assert!(check(&[release_with("1.+2", "other"), release("1.2")])
            .unwrap_err()
            .contains("more than one"));
        assert!(check(&[release("1.2"), release_with("1.+2", "sum-1.2")]).is_ok());
    }

    #[test]
    fn get_releases_with_the_same_version_must_be_the_same_cabinet() {
        let device0 = device(device_flags::UPDATABLE);
        let approved = approve(&device0, "1.2");
        let none = DaemonProps::default();
        let offered = [release("1.2")];
        let check = |all: &[FwRelease]| {
            revalidate_install(&approved, Some(&device0), &offered, all, &[], false, none)
        };
        assert!(check(&[release("1.2"), release("1.1")]).is_ok());
        // Same version on another branch/remote with another checksum.
        assert!(check(&[release("1.2"), release_with("1.2", "branch")]).is_err());
        // "1.2.0" is the same version to fwupd.
        assert!(check(&[release("1.2"), release_with("1.2.0", "other")])
            .unwrap_err()
            .contains("more than one"));
        // Same cabinet under the other spelling is fine.
        assert!(check(&[release("1.2"), release_with("1.2.0", "sum-1.2")]).is_ok());
        // Hex vs. plain spelling: cannot tell, refuse.
        let hex = approve(&device0, "0x0102");
        let offered_hex = [release("0x0102")];
        assert!(revalidate_install(
            &hex,
            Some(&device0),
            &offered_hex,
            &[release("0x0102"), release_with("0x102", "z")],
            &[],
            false,
            none
        )
        .unwrap_err()
        .contains("cannot"));
    }

    #[test]
    fn a_changed_composite_id_is_refused() {
        let device0 = device(device_flags::UPDATABLE);
        let approved = approve(&device0, "2.0");
        let mut moved = device0.clone();
        moved.composite_id = "dock".into();
        let rel = [release("2.0")];
        assert!(revalidate_install(
            &approved,
            Some(&moved),
            &rel,
            &rel,
            &[],
            false,
            DaemonProps::default()
        )
        .unwrap_err()
        .contains("composite"));
    }

    #[test]
    fn the_affected_set_must_not_change() {
        let device0 = device(device_flags::UPDATABLE);
        let mut approved = approve(&device0, "2.0");
        approved.affected = vec![affected("b"), affected("a")];
        let none = DaemonProps::default();
        let rel = [release("2.0")];
        let check = |now: &[FwAffected]| {
            revalidate_install(&approved, Some(&device0), &rel, &rel, now, false, none)
        };
        assert!(check(&[affected("a"), affected("b")]).is_ok());
        assert!(check(&[affected("a")]).is_err());
        assert!(check(&[affected("a"), affected("b"), affected("c")]).is_err());
        let fde = FwAffected {
            affects_fde: true,
            ..affected("b")
        };
        assert!(check(&[affected("a"), fde]).is_err());
    }

    #[test]
    fn install_is_only_reported_when_it_took_effect() {
        let before = device(device_flags::UPDATABLE);
        let verify = |after: &FwDevice, tail| verify_install(&before, Some(after), "2.0", tail);
        let mut after = before.clone();
        after.version = "2.0".into();
        assert_eq!(verify(&after, ""), InstallOutcome::Updated("2.0".into()));
        // Another version than the approved one is not "updated".
        let mut other = before.clone();
        other.version = "1.9".into();
        assert!(matches!(
            verify(&other, "tail"),
            InstallOutcome::NotApplied(m) if m.contains("1.9") && m.contains("2.0")
        ));
        // A missing version cannot be verified.
        let mut blank = before.clone();
        blank.version = String::new();
        assert!(matches!(verify(&blank, ""), InstallOutcome::Unverified(_)));
        // Staged only if the update state changed during this operation.
        let mut staged = before.clone();
        staged.update_state = update_state::NEEDS_REBOOT;
        assert_eq!(verify(&staged, ""), InstallOutcome::Pending);
        staged.update_state = update_state::PENDING;
        assert_eq!(verify(&staged, ""), InstallOutcome::Pending);
        // Already pending before: no change, no claim.
        let mut was_pending = before.clone();
        was_pending.update_state = update_state::PENDING;
        assert!(matches!(
            verify_install(&was_pending, Some(&was_pending), "2.0", ""),
            InstallOutcome::NotApplied(_)
        ));
        // Flags alone (UEFI devices advertise NEEDS_REBOOT up front) prove nothing.
        let mut reboot = before.clone();
        reboot.flags |= device_flags::NEEDS_REBOOT | device_flags::NEEDS_SHUTDOWN;
        reboot.problems = 1 << 3;
        assert!(matches!(verify(&reboot, ""), InstallOutcome::NotApplied(_)));
        // A power-blocked run exits 0 but changes nothing.
        let mut failed = before.clone();
        failed.update_state = update_state::FAILED;
        failed.update_error = "Not enough battery".into();
        assert!(matches!(
            verify(&failed, "tail"),
            InstallOutcome::NotApplied(m) if m.contains("Not enough battery")
        ));
        assert!(matches!(
            verify(&before, "Nothing to do"),
            InstallOutcome::NotApplied(m) if m.contains("Nothing to do")
        ));
        assert!(matches!(
            verify(&before, ""),
            InstallOutcome::NotApplied(m) if m.contains("no reason")
        ));
        assert_eq!(
            verify_install(&before, None, "2.0", ""),
            InstallOutcome::DeviceGone
        );
    }

    #[test]
    fn refresh_is_forced_only_for_stale_data_and_never_without_remotes() {
        let fresh = MetadataAge::Age {
            secs: 60,
            remote: "lvfs".into(),
        };
        let stale = MetadataAge::Age {
            secs: STALE_AFTER_SECS,
            remote: "lvfs".into(),
        };
        let missing = MetadataAge::Missing("lvfs".into());
        let plan = |age: Option<&MetadataAge>, cooling| refresh_plan(age, cooling);
        assert_eq!(plan(Some(&fresh), false), RefreshPlan::Run { force: false });
        assert_eq!(plan(Some(&stale), false), RefreshPlan::Run { force: true });
        assert_eq!(
            plan(Some(&missing), false),
            RefreshPlan::Run { force: true }
        );
        assert!(matches!(
            plan(Some(&MetadataAge::NoRemotes), false),
            RefreshPlan::Disabled(r) if r.contains("No enabled")
        ));
        assert!(matches!(plan(None, false), RefreshPlan::Disabled(_)));
        // Right after a successful refresh the button waits.
        assert!(matches!(plan(Some(&stale), true), RefreshPlan::Disabled(_)));
        assert!(MetadataAge::NoRemotes
            .banner()
            .unwrap()
            .contains("nothing to refresh"));
    }

    #[test]
    fn refresh_success_needs_a_remote_whose_time_advanced() {
        let r = |id: &str, enabled, kind, t| remote(id, enabled, kind, t);
        let before = [r("lvfs", true, 1, 100), r("vendor", true, 1, u64::MAX)];
        // Unchanged times: nothing was refreshed.
        assert!(advanced_remotes(&before, &before).is_empty());
        // One advanced, one still missing.
        let after = [r("lvfs", true, 1, 200), r("vendor", true, 1, u64::MAX)];
        assert_eq!(advanced_remotes(&before, &after), ["lvfs"]);
        // A missing cache that now exists counts.
        let after = [r("lvfs", true, 1, 100), r("vendor", true, 1, 50)];
        assert_eq!(advanced_remotes(&before, &after), ["vendor"]);
        // Time going backwards, disabled and non-download remotes do not.
        let after = [
            r("lvfs", true, 1, 50),
            r("vendor", false, 1, 500),
            r("local", true, 0, 500),
        ];
        assert!(advanced_remotes(&before, &after).is_empty());
        let ok: Result<(), String> = Ok(());
        let nothing: Result<(), String> = Err("Nothing to do: fwupd reports".into());
        let adv = ["lvfs".to_string()];
        assert_eq!(
            refresh_outcome(&adv, true, &ok),
            (
                "Firmware metadata refreshed (lvfs).".to_string(),
                RefreshKind::Refreshed
            )
        );
        // Stale data that did not move is a failure.
        assert_eq!(refresh_outcome(&[], true, &ok).1, RefreshKind::Failed);
        assert_eq!(refresh_outcome(&[], true, &nothing).1, RefreshKind::Failed);
        // Recent data that fwupdmgr declined to download is fine.
        assert_eq!(refresh_outcome(&[], false, &ok).1, RefreshKind::UpToDate);
        let up = refresh_outcome(&[], false, &nothing);
        assert_eq!(up.1, RefreshKind::UpToDate);
        assert!(up.0.contains("already up to date"));
        // A failure after some remotes advanced is not a clean refresh.
        let partial = refresh_outcome(&adv, true, &Err("fwupdmgr failed (exit status 1)".into()));
        assert_eq!(partial.1, RefreshKind::Failed);
        assert!(partial.0.contains("lvfs") && partial.0.contains("exit status 1"));
        assert_eq!(
            refresh_outcome(&adv, true, &nothing).1,
            RefreshKind::Refreshed
        );
        // Other errors stay errors.
        let broken: Result<(), String> = Err("fwupdmgr failed (exit status 1)".into());
        assert_eq!(refresh_outcome(&[], false, &broken).1, RefreshKind::Failed);
    }

    #[test]
    fn probe_keeps_bus_errors_unless_fwupd_is_listed() {
        let owner = |b: bool| Ok((b,).to_variant());
        let names =
            |n: &[&str]| Ok((n.iter().map(ToString::to_string).collect::<Vec<_>>(),).to_variant());
        let err = |m: &str| Err::<glib::Variant, String>(m.to_string());
        let listed = probe_result(owner(true), err("boom"));
        assert!(listed.listed && listed.errors.is_empty());
        let both = probe_result(err("a"), err("b"));
        assert!(!both.listed);
        assert_eq!(both.errors, ["NameHasOwner: a", "ListActivatableNames: b"]);
        let one = probe_result(owner(false), err("b"));
        assert_eq!(one.errors, ["ListActivatableNames: b"]);
        let clean = probe_result(owner(false), names(&["x"]));
        assert!(!clean.listed && clean.errors.is_empty());
    }

    #[test]
    fn output_tail_keeps_the_last_lines() {
        let lines: Vec<String> = ["a", "", "b", "  ", "c", "d"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(tail_lines(&lines, 2), "c / d");
        assert_eq!(tail_lines(&lines, 10), "a / b / c / d");
        assert_eq!(tail_lines(&[], 3), "");
    }

    #[test]
    fn owner_changes_map_to_service_events() {
        assert_eq!(owner_transition(true, false), Some(ServiceEvent::Stopped));
        assert_eq!(owner_transition(false, true), Some(ServiceEvent::Started));
        assert_eq!(owner_transition(true, true), None);
        assert_eq!(owner_transition(false, false), None);
    }

    #[test]
    fn command_lines() {
        assert_eq!(refresh_args(true), ["refresh", "--force"]);
        assert_eq!(refresh_args(false), ["refresh"]);
        assert_eq!(
            install_args("0123abcd", "1.2.3").unwrap(),
            [
                "install",
                "0123abcd",
                "1.2.3",
                "--assume-yes",
                "--no-reboot-check"
            ]
        );
        assert!(install_args("0123abcd", "0x01020304").is_some());
        assert!(install_args("0123abcd", "1.2-rc1+b3").is_some());
        for bad in ["", "-y", "--help", "a b", "a;b", "a\nb", "$(x)", "é"] {
            assert!(install_args(bad, "1.0").is_none(), "{bad:?}");
        }
        for bad in ["", "-1.0", "--force", "1 0", "1.0\n", "1.0é", "a\0b"] {
            assert!(install_args("0123abcd", bad).is_none(), "{bad:?}");
        }
        assert!(install_args(&"a".repeat(129), "1.0").is_none());
        assert!(install_args("0123abcd", &"1".repeat(129)).is_none());
    }

    #[test]
    fn finds_fwupdmgr_only_if_executable() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let root = test_support::PrivateDir::new("fw-path");
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        for (dir, mode) in [(&a, 0o644), (&b, 0o755)] {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(dir.join("fwupdmgr"))
                .unwrap()
                .write_all(b"")
                .unwrap();
        }
        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(find_fwupdmgr(&path), Some(b.join("fwupdmgr")));
        assert_eq!(find_fwupdmgr(a.as_os_str()), None);
        assert_eq!(find_fwupdmgr(std::ffi::OsStr::new("")), None);
    }

    #[test]
    fn log_lines_are_cleaned() {
        assert_eq!(clean_log_line("plain"), "plain");
        assert_eq!(clean_log_line("\u{1b}[1;32mok\u{1b}[0m done"), "ok done");
        assert_eq!(clean_log_line("10%\r50%\r100%"), "100%");
        assert_eq!(clean_log_line("a\0b\u{7}c\td"), "abc\td");
        assert_eq!(clean_log_line("\u{1b}]0;title\u{7}text"), "text");
        assert_eq!(clean_log_line("\u{1b}[31"), "");
        assert_eq!(clean_log_line("x\u{1b}"), "x");
        assert_eq!(clean_log_line("\r"), "");
    }

    #[test]
    fn line_splitter_handles_chunks_and_long_lines() {
        let mut splitter = LineSplitter::default();
        assert!(splitter.push(b"hel").is_empty());
        assert_eq!(splitter.push(b"lo\nwor"), ["hello"]);
        assert_eq!(splitter.push(b"ld\n\nrest"), ["world", ""]);
        assert_eq!(splitter.finish().as_deref(), Some("rest"));
        assert_eq!(splitter.finish(), None);
        let long = vec![b'x'; MAX_LINE * 2 + 3];
        let lines = splitter.push(&long);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.len() == MAX_LINE));
        assert_eq!(splitter.finish().map(|l| l.len()), Some(3));
        // Invalid UTF-8 is replaced, not fatal.
        assert_eq!(splitter.push(b"a\xffb\n"), ["a\u{fffd}b"]);
    }

    #[test]
    fn exit_status_text() {
        assert!(describe_exit(Some(0), false).is_ok());
        assert!(describe_exit(Some(2), false)
            .unwrap_err()
            .contains("Nothing to do"));
        assert!(describe_exit(Some(1), false)
            .unwrap_err()
            .contains("status 1"));
        assert!(describe_exit(None, false).is_err());
        assert!(describe_exit(Some(0), true).is_err());
    }
}
