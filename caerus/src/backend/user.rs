// SPDX-License-Identifier: GPL-3.0-or-later
use caerus_core::process;

/// Whoever Caerus runs as, or `None` if that cannot be found out.
pub fn effective_id() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    process::parse_users(&status).map(|(_, effective)| effective)
}
