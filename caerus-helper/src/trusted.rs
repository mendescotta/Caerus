// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that only root can have put there. An ordinary user could otherwise
//! swap a folder for a link between a check and the write that follows it.
use crate::Error;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const WRITABLE_BY_OTHERS: u32 = 0o022;

/// The root of the file system and the user who has to own everything in it.
#[derive(Debug, Clone)]
pub struct Root {
    pub path: PathBuf,
    pub owner: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    /// Also creates the file.
    Write,
}

impl Root {
    pub fn system() -> Self {
        Self {
            path: "/".into(),
            owner: 0,
        }
    }

    pub fn join(&self, absolute: &str) -> PathBuf {
        self.path.join(absolute.trim_start_matches('/'))
    }

    /// Checks a folder and all folders above it.
    pub fn check_folder(&self, absolute: &str) -> Result<(), Error> {
        let mut path = self.path.clone();
        for part in absolute.split('/').filter(|part| !part.is_empty()) {
            path.push(part);
            let metadata = fs::symlink_metadata(&path).map_err(Error::file(&path))?;
            if metadata.is_symlink() {
                return Err(Error::refused(path, "is a symbolic link"));
            }
            if !metadata.is_dir() {
                return Err(Error::refused(path, "is not a directory"));
            }
            self.check(&path, &metadata)?;
        }
        Ok(())
    }

    /// Opens a regular file, or returns `None` if there is nothing to read.
    pub fn open(&self, path: &Path, access: Access) -> Result<Option<File>, Error> {
        let is_writing = access == Access::Write;
        if regular_file(path)?.is_none() && !is_writing {
            return Ok(None);
        }
        let mut options = OpenOptions::new();
        options.read(true).write(is_writing).create(is_writing);
        let file = options.mode(0o600).open(path).map_err(Error::file(path))?;
        let metadata = file.metadata().map_err(Error::file(path))?;
        check_same(path, &metadata)?;
        self.check(path, &metadata)?;
        Ok(Some(file))
    }

    pub fn check(&self, path: &Path, metadata: &Metadata) -> Result<(), Error> {
        self.check_owner(path, metadata)?;
        if metadata.mode() & WRITABLE_BY_OTHERS != 0 {
            return Err(Error::refused(path, "is writable by other users"));
        }
        Ok(())
    }

    pub fn check_owner(&self, path: &Path, metadata: &Metadata) -> Result<(), Error> {
        if metadata.uid() != self.owner {
            return Err(Error::refused(path, "is not owned by root"));
        }
        Ok(())
    }
}

/// What is known about a file, or `None` if there is none. Links are refused.
pub fn regular_file(path: &Path) -> Result<Option<Metadata>, Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata)),
        Ok(_) => Err(Error::refused(path, "is not a regular file")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::file(path)(error)),
    }
}

/// Checks that what was opened is what the path still leads to.
pub fn check_same(path: &Path, opened: &Metadata) -> Result<(), Error> {
    let is_same = |now: Metadata| (now.dev(), now.ino()) == (opened.dev(), opened.ino());
    if regular_file(path)?.is_some_and(is_same) {
        return Ok(());
    }
    Err(Error::refused(path, "changed while it was checked"))
}
