// SPDX-License-Identifier: GPL-3.0-or-later
//! Installing or deleting the new version of a configuration file that the
//! package manager left beside the changed one.
//!
//! Both happen in steps, and each step checks again that the files are those
//! the user has seen. Up to the moment the new file is in place, any failure
//! leaves everything as it was. One gap is left: whoever replaces the old file,
//! as root, between the last check and that moment loses the replacement.
mod replacement;

pub use replacement::{Installed, Replacement};

use crate::Error;
use crate::files::{self, Temporary};
use crate::trusted::{self, Root};
use caerus_core::backend::Backend;
use caerus_core::pending::{self, Command, Decision, Identity};
use std::fs::{self, File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const NS_PER_SECOND: i128 = 1_000_000_000;
const CHANGED: &str = "changed since it was reviewed; refresh the list and review it again";
const LEFT: &str =
    "changed since it was reviewed; refresh the list and review it again; it was left in place";
const RECOVERABLE: &str = "changed since it was reviewed; it was not removed and is kept as";

/// A pending file that is still the reviewed one.
pub struct Pending {
    path: PathBuf,
    file: File,
    metadata: Metadata,
    reviewed: Identity,
    /// The file it is the new version of.
    base: PathBuf,
}

/// A pending file under a private name, where nobody replaces it.
pub struct Captured {
    original: PathBuf,
    private: PathBuf,
    reviewed: Identity,
}

/// Carries out the user's decision and says what was done.
pub fn resolve(root: &Root, backend: Backend, command: &Command) -> Result<String, Error> {
    let pending = Pending::open(root, backend, command)?;
    match command.decision {
        Decision::Discard => {
            let captured = pending.capture()?;
            captured.delete()?;
            Ok(format!("removed {}", captured.original.display()))
        }
        Decision::Accept { base } => {
            let replacement = Replacement::stage(root, pending, base)?;
            replacement.check()?;
            replacement.publish()?.finish()
        }
    }
}

impl Pending {
    pub fn open(root: &Root, backend: Backend, command: &Command) -> Result<Self, Error> {
        let base = root.join(&pending::base_path(command.path, backend)?);
        let (folder, _) = command.path.rsplit_once('/').unwrap_or_default();
        root.check_folder(folder)?;
        let path = root.join(command.path);
        if trusted::regular_file(&path)?.is_none() {
            return Err(Error::refused(path, "does not exist"));
        }
        let file = File::open(&path).map_err(Error::file(&path))?;
        let metadata = file.metadata().map_err(Error::file(&path))?;
        trusted::check_same(&path, &metadata)?;
        root.check_owner(&path, &metadata)?;
        if metadata.nlink() != 1 {
            return Err(Error::refused(path, "has several hard links"));
        }
        if identify(&metadata) != command.pending {
            return Err(Error::refused(path, CHANGED));
        }
        // It may be missing, but nothing else may be in its place.
        trusted::regular_file(&base)?;
        Ok(Self {
            path,
            file,
            metadata,
            reviewed: command.pending,
            base,
        })
    }

    /// Checks both the open file and the one that has its name now.
    fn check(&self) -> Result<(), Error> {
        let opened = self.file.metadata().map_err(Error::file(&self.path))?;
        let is_same = identify(&opened) == self.reviewed;
        if is_same && is_unchanged(&self.path, Some(self.reviewed))? {
            return Ok(());
        }
        Err(Error::refused(&self.path, CHANGED))
    }

    /// Moves the file away, so that the one that gets deleted is the one that
    /// gets checked.
    pub fn capture(self) -> Result<Captured, Error> {
        if !is_unchanged(&self.path, Some(self.reviewed))? {
            return Err(Error::refused(self.path, LEFT));
        }
        let private = files::private_name(&self.path);
        fs::rename(&self.path, &private).map_err(Error::file(&self.path))?;
        Ok(Captured {
            original: self.path,
            private,
            reviewed: self.reviewed,
        })
    }
}

impl Captured {
    pub fn delete(&self) -> Result<(), Error> {
        if has_content(&self.private, &self.reviewed) {
            return fs::remove_file(&self.private).map_err(Error::file(&self.private));
        }
        // A link, unlike a new name, does not replace what is there by now.
        let is_back = fs::hard_link(&self.private, &self.original)
            .and_then(|()| fs::remove_file(&self.private));
        Err(match is_back {
            Ok(()) => Error::refused(&self.original, LEFT),
            Err(_) => Error::Saved {
                path: self.original.clone(),
                reason: RECOVERABLE,
                place: self.private.clone(),
            },
        })
    }
}

pub fn identify(metadata: &Metadata) -> Identity {
    let time = |seconds, ns| i128::from(seconds) * NS_PER_SECOND + i128::from(ns);
    Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.size(),
        modified_ns: time(metadata.mtime(), metadata.mtime_nsec()),
        changed_ns: time(metadata.ctime(), metadata.ctime_nsec()),
    }
}

/// `reviewed` is `None` if there was no file.
fn is_unchanged(path: &Path, reviewed: Option<Identity>) -> Result<bool, Error> {
    let now = trusted::regular_file(path)?;
    Ok(now.as_ref().map(identify) == reviewed)
}

/// For a file that we linked or renamed ourselves.
fn has_content(path: &Path, reviewed: &Identity) -> bool {
    let now = trusted::regular_file(path).ok().flatten();
    now.is_some_and(|now| identify(&now).is_same_content(reviewed))
}

/// `<base><suffix>`
fn beside(base: &Path, suffix: &str) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Gives a file under a private name one that the user can find.
fn save(file: Temporary, base: &Path) -> PathBuf {
    let names = (0..100).map(|number| match number {
        0 => beside(base, ".caerus-displaced"),
        _ => beside(base, &format!(".caerus-displaced.{number}")),
    });
    for name in names {
        if fs::hard_link(file.path(), &name).is_ok() {
            return name;
        }
    }
    file.keep()
}
