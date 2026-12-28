// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration files the package manager left next to ones the user
//! modified: XBPS writes `<path>.new-<version>_<revision>` and keeps the
//! user's file, APK writes `<path>.apk-new`. This module finds them and
//! diffs them against the current file, all unprivileged and read-only;
//! accepting or discarding goes through the helper (`CONFNEW_*`).

mod diff;
mod scan;
#[cfg(test)]
mod tests;

use caerus_core::backend::Backend;
use caerus_core::pending::{self, Identity};
pub use diff::{classify_line, diff_pending, unified_diff, Diff, LineKind};
pub use scan::{scan_system, try_scan};
use std::fs;
use std::io::{self};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The naming scheme of the backend this build drives.
pub const BACKEND: Backend = if cfg!(feature = "apk") {
    Backend::Apk
} else {
    Backend::Xbps
};

/// A file's state as seen by the current user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub readable: bool,
}

/// What is at the base path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseState {
    Missing,
    /// A regular file (which the user may or may not be able to read).
    Regular(FileInfo),
    /// Something Caerus will not replace: a symlink, directory, ... The text
    /// says what it is.
    Unsupported(String),
}

/// A directory on the way to a pending file, as the scan saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirId {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl DirId {
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).ok()?;
        meta.file_type().is_dir().then(|| Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// Still the same real directory, not a link someone swapped in.
    fn intact(&self) -> bool {
        Self::of(&self.path).is_some_and(|now| now == *self)
    }
}

fn chain_intact(chain: &[DirId]) -> bool {
    chain.iter().all(DirId::intact)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingConfig {
    /// Every directory from `/etc` down to the file's directory.
    pub parents: Vec<DirId>,
    /// The file the package manager kept for the user (may not exist).
    pub base: PathBuf,
    pub base_state: BaseState,
    /// The new file shipped by the package.
    pub new_path: PathBuf,
    pub new_info: FileInfo,
    /// What the scan saw of the new file and of a regular base; sent to the
    /// helper so it refuses files replaced after the review.
    pub new_identity: Identity,
    pub base_identity: Option<Identity>,
    /// XBPS `<version>_<revision>`; always `None` for APK.
    pub version: Option<String>,
}

/// Opens `path` for reading without following a final symlink and without
/// blocking on a FIFO or device, and returns it only if the opened
/// descriptor is a regular file.
fn open_regular(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, meta))
}

fn identify(meta: &fs::Metadata) -> Identity {
    let time = |seconds, ns| i128::from(seconds) * 1_000_000_000 + i128::from(ns);
    Identity {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.size(),
        modified_ns: time(meta.mtime(), meta.mtime_nsec()),
        changed_ns: time(meta.ctime(), meta.ctime_nsec()),
    }
}

impl PendingConfig {
    /// The absolute path in the form the helper accepts, if it does.
    pub fn helper_path(&self) -> Option<&str> {
        let path = self.new_path.to_str()?;
        pending::base_path(path, BACKEND).ok()?;
        Some(path)
    }

    /// The current file's details, if it is a regular file.
    #[cfg(test)]
    fn base_info(&self) -> Option<&FileInfo> {
        match &self.base_state {
            BaseState::Regular(info) => Some(info),
            _ => None,
        }
    }

    /// Whether the helper can act on this entry (accepting needs a missing
    /// or regular base; a symlink or directory is never replaced).
    pub fn actionable(&self) -> bool {
        self.helper_path().is_some() && !matches!(self.base_state, BaseState::Unsupported(_))
    }
}
