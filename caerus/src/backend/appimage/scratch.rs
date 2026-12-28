// SPDX-License-Identifier: GPL-3.0-or-later
//! Scratch directories for downloads and extractions, and clearing away what a
//! killed Caerus left in them.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where scratch directories go: `$XDG_CACHE_HOME/caerus` (or
/// `~/.cache/caerus`), falling back to the shared temp dir. Not
/// `$XDG_RUNTIME_DIR`: that is usually a small tmpfs (about 10% of RAM),
/// which a large AppImage's extraction or a downloaded update could fill.
pub(super) fn scratch_base_from(
    cache_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    cache_home
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|h| h.is_absolute())
                .map(|h| h.join(".cache"))
        })
        .map_or_else(std::env::temp_dir, |cache| cache.join("caerus"))
}

pub(super) fn scratch_base_dir() -> PathBuf {
    scratch_base_from(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME"))
}

/// Creates a fresh, exclusively-owned scratch directory, mode 0700, under
/// `scratch_base_dir()` (created 0700 first if missing).
/// Uses `create_dir` (never `create_dir_all`) so a pre-existing path —
/// planted by another local user as a symlink or directory in a shared
/// `/tmp` — is never silently reused; a name collision retries with a
/// fresh one instead.
pub(crate) fn unique_scratch_dir(prefix: &str) -> std::io::Result<PathBuf> {
    unique_scratch_dir_at(&scratch_base_dir(), prefix)
}

pub(super) fn unique_scratch_dir_at(base: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    if base != std::env::temp_dir() {
        builder.recursive(true).create(base)?;
        builder.recursive(false);
    }
    for _ in 0..16 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let candidate = base.join(format!("{prefix}-{}-{n}-{nanos:x}", std::process::id()));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "could not allocate a unique scratch directory",
    ))
}

/// Names the folder an AppImage is run from when the cache cannot run
/// programs.
pub(super) const RUNNER_PREFIX: &str = "caerus-runner-";

/// Where those folders go. Both may hold files of other programs, the second
/// also those of other users.
pub(super) fn runner_bases() -> impl Iterator<Item = PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([std::env::temp_dir()])
}

/// Removes what a Caerus that was killed or quit halfway left behind. Only
/// downloads and extractions: the hidden files next to an installed AppImage
/// may be the user's own.
pub fn sweep_scratch() {
    let base = scratch_base_dir();
    // Never the shared temp directory `scratch_base_dir` can fall back to.
    if base != std::env::temp_dir() {
        sweep_scratch_in(&base);
    }
    if let Some(user) = crate::backend::user::effective_id() {
        for base in runner_bases() {
            sweep_runners_in(&base, user);
        }
    }
}

pub(super) fn sweep_scratch_in(base: &Path) {
    remove_abandoned(base, |entry| scratch_owner(entry.file_name().to_str()?));
}

/// `base` is shared, so only folders of `user` with exactly our kind of name
/// are looked at.
pub(super) fn sweep_runners_in(base: &Path, user: u32) {
    use std::os::unix::fs::MetadataExt;
    remove_abandoned(base, |entry| {
        let name = entry.file_name();
        let (pid, count) = name
            .to_str()?
            .strip_prefix(RUNNER_PREFIX)?
            .split_once('-')?;
        count.parse::<u64>().ok()?;
        // Of the entry itself: a link is not followed.
        let metadata = entry.metadata().ok()?;
        (metadata.is_dir() && metadata.uid() == user).then(|| pid.parse().ok())?
    });
}

/// Removes the entries of `base` whose process, as told by `owner`, is gone.
fn remove_abandoned(base: &Path, owner: impl Fn(&std::fs::DirEntry) -> Option<u32>) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    if !Path::new("/proc/self").exists() {
        return;
    }
    for entry in entries.flatten() {
        let Some(pid) = owner(&entry) else {
            continue;
        };
        if !Path::new(&format!("/proc/{pid}")).exists() {
            let path = entry.path();
            // Left for the next start if it cannot be removed now.
            let _ = match entry.file_type() {
                Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(path),
                _ => std::fs::remove_file(path),
            };
        }
    }
}

/// The process that made a scratch directory (`caerus-appimage-hub-PID-…`)
/// or a partial download (`.NAME.part-PID-…`); `None` for any other name.
fn scratch_owner(name: &str) -> Option<u32> {
    let rest = [
        "caerus-appimage-update-",
        "caerus-appimage-hub-",
        "caerus-appimage-extract-",
    ]
    .iter()
    .find_map(|prefix| name.strip_prefix(prefix))
    .or_else(|| Some(name.strip_prefix('.')?.rsplit_once(".part-")?.1))?;
    rest.split('-').next()?.parse().ok()
}

/// Removes its directory on drop, so every early return out of `integrate`
/// (a failed extraction, a missing desktop entry, a failed move) still
/// cleans up the scratch directory instead of leaking it.
pub(crate) struct ScratchGuard(pub(crate) PathBuf);

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        // A left-over file only takes space.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
