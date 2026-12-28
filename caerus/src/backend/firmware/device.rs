// SPDX-License-Identifier: GPL-3.0-or-later
//! A device fwupd knows, and what keeps it from being updated.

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
pub(super) const PROBLEMS: [(u64, &str); 14] = [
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
