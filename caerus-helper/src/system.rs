// SPDX-License-Identifier: GPL-3.0-or-later
use caerus_core::backend::Backend;
use caerus_core::process;
use std::fs;
use std::path::Path;

const TOOL_FOLDERS: [&str; 4] = ["/usr/bin", "/usr/sbin", "/bin", "/sbin"];

/// If the user cannot be determined, it is not root.
pub fn is_root() -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    matches!(process::parse_users(&status), Some((0, _)))
}

pub fn backend() -> Option<Backend> {
    // Without the file, the installed package manager decides.
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    Backend::detect(&release, |tool| {
        let mut folders = TOOL_FOLDERS.iter().map(Path::new);
        folders.any(|folder| folder.join(tool).is_file())
    })
}
