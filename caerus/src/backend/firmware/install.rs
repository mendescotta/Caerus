// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether an update may be installed, what it affects, and whether it worked.
use super::command::valid_device_id;
use super::device::{device_flags, problem_reasons, update_state, FwDevice};
use super::version::{version_match, VersionMatch};
use super::{DaemonProps, FwRelease};

/// `FWUPD_BATTERY_LEVEL_INVALID`: the daemon reports "unknown" (or "on AC").
const BATTERY_LEVEL_INVALID: u32 = 101;

/// Whether two releases are the same cabinet: they share a checksum.
pub fn same_cabinet(a: &FwRelease, b: &FwRelease) -> bool {
    a.checksums.iter().any(|c| b.checksums.contains(c))
}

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
