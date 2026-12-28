// SPDX-License-Identifier: GPL-3.0-or-later
//! Finding the new configuration files packages left in `/etc`.
use super::{
    chain_intact, identify, open_regular, BaseState, DirId, FileInfo, PendingConfig, BACKEND,
};
use caerus_core::backend::Backend;
use caerus_core::pending::{Identity, Name};
use std::fs;
use std::io::{self};
use std::path::Path;

/// Directories below `/etc` that are searched (`/etc/a/b/c/d/x` is depth 4).
const MAX_DEPTH: usize = 6;

/// Directory entries examined in one scan.
pub(super) const MAX_ENTRIES: usize = 200_000;

/// Pending files reported.
const MAX_RESULTS: usize = 1000;

fn info_of(path: &Path, meta: &fs::Metadata) -> FileInfo {
    FileInfo {
        size: meta.len(),
        modified: meta.modified().ok(),
        readable: open_regular(path).is_ok(),
    }
}

fn describe_kind(kind: fs::FileType) -> &'static str {
    if kind.is_symlink() {
        "a symbolic link"
    } else if kind.is_dir() {
        "a directory"
    } else {
        "not a regular file"
    }
}

/// Classifies the base path without following links.
fn base_state_of(base: &Path) -> (BaseState, Option<Identity>) {
    match fs::symlink_metadata(base) {
        Ok(meta) if meta.file_type().is_file() => (
            BaseState::Regular(info_of(base, &meta)),
            Some(identify(&meta)),
        ),
        Ok(meta) => (
            BaseState::Unsupported(describe_kind(meta.file_type()).to_string()),
            None,
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (BaseState::Missing, None),
        Err(e) => (
            BaseState::Unsupported(format!("cannot be examined: {e}")),
            None,
        ),
    }
}

/// Searches `<root>/etc` for pending files (`root` is `/` outside tests).
/// Symbolic links are neither followed nor reported, unreadable directories
/// below `etc` are skipped, and the search is bounded in depth and size. An
/// `etc` that cannot be listed is an error, not an empty result.
pub fn try_scan(root: &Path, backend: Backend) -> Result<Vec<PendingConfig>, String> {
    let etc = root.join("etc");
    scan_listing(root, backend).map_err(|e| format!("Cannot read {}: {e}", etc.display()))
}

/// [`try_scan`] without the root check: an unreadable `etc` yields nothing.
#[cfg(test)]
pub(super) fn scan(root: &Path, backend: Backend) -> Vec<PendingConfig> {
    scan_listing(root, backend).unwrap_or_default()
}

/// The scan itself. The only error is the listing of `<root>/etc` that the
/// scan actually uses (a single open, so there is no second attempt whose
/// failure could be mistaken for "nothing pending"); child directories
/// that cannot be listed are skipped.
fn scan_listing(root: &Path, backend: Backend) -> io::Result<Vec<PendingConfig>> {
    let mut found = Vec::new();
    let mut budget = MAX_ENTRIES;
    let mut chain = Vec::new();
    walk(
        &root.join("etc"),
        backend,
        1,
        &mut budget,
        &mut found,
        &mut chain,
    )?;
    found.sort_by(|a, b| a.new_path.cmp(&b.new_path));
    Ok(found)
}

pub fn scan_system() -> Result<Vec<PendingConfig>, String> {
    try_scan(Path::new("/"), BACKEND)
}

fn walk(
    dir: &Path,
    backend: Backend,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<PendingConfig>,
    chain: &mut Vec<DirId>,
) -> io::Result<()> {
    // `dir` must itself be a real directory, not a symlink to one.
    let Some(id) = DirId::of(dir) else {
        // Not a real directory: nothing to scan, but a directory that
        // cannot be listed at all is reported.
        return fs::read_dir(dir).map(drop);
    };
    chain.push(id);
    let result = walk_entries(dir, backend, depth, budget, found, chain);
    chain.pop();
    result
}

pub(super) fn walk_entries(
    dir: &Path,
    backend: Backend,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<PendingConfig>,
    chain: &mut Vec<DirId>,
) -> io::Result<()> {
    let entries = fs::read_dir(dir)?;
    // The directory that was opened is the one that was checked.
    if !chain_intact(chain) {
        return Ok(());
    }
    for entry in entries.flatten() {
        if *budget == 0 || found.len() >= MAX_RESULTS {
            return Ok(());
        }
        *budget -= 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if depth < MAX_DEPTH && chain_intact(chain) {
                // A child directory that cannot be listed is skipped.
                let _ = walk(&path, backend, depth + 1, budget, found, chain);
            }
        } else if kind.is_file() {
            let name = entry.file_name();
            let Some(pending) = name.to_str().and_then(|name| Name::parse(name, backend)) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let base = path.with_file_name(pending.base);
            let (base_state, base_identity) = base_state_of(&base);
            found.push(PendingConfig {
                parents: chain.clone(),
                base,
                base_state,
                base_identity,
                new_identity: identify(&meta),
                new_info: info_of(&path, &meta),
                version: pending.version.map(str::to_owned),
                new_path: path,
            });
        }
    }
    Ok(())
}
