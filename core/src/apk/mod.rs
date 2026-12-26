// SPDX-License-Identifier: GPL-3.0-or-later
pub mod key;
pub mod repository;

use alloc::format;
use alloc::string::String;
use key::Key;
use repository::Repository;

/// The command that adds a repository together with its key.
pub fn add_command(repository: Repository, key: Option<&Key>) -> String {
    let key = key.map_or(String::new(), |key| format!(" {}", key.encode()));
    format!("APK_ADDREPO {}{key}", repository.line())
}
