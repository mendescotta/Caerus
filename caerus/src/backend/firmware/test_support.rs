// SPDX-License-Identifier: GPL-3.0-or-later
//! Private scratch directories for tests: created atomically with mode 0700
//! (so one that already exists, e.g. planted by another user at a guessable
//! name, makes creation fail and the next name is tried) and removed on drop.
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) struct PrivateDir(PathBuf);

impl PrivateDir {
    pub(crate) fn new(tag: &str) -> Self {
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

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // A left-over file only takes space.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
