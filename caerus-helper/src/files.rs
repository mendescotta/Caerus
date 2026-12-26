// SPDX-License-Identifier: GPL-3.0-or-later
//! Replacing files in one step, so that nobody ever sees half of one.
use crate::Error;
use std::collections::BTreeSet;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read};
use std::mem;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

pub const NEW_FILE_MODE: u32 = 0o644;

/// A file under a private name, removed unless it is kept.
pub struct Temporary(PathBuf);

/// A complete file beside its target, not visible yet.
pub struct Staged {
    temporary: Temporary,
    target: PathBuf,
    purpose: Purpose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Never replaces anything.
    Create,
    Replace,
}

/// Owner and mode of a file.
#[derive(Debug, Clone, Copy)]
pub struct Attributes {
    /// User and group, or whoever writes it.
    pub owner: Option<(u32, u32)>,
    pub mode: u32,
}

impl Temporary {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn keep(mut self) -> PathBuf {
        mem::take(&mut self.0)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // It is already gone if it was renamed or kept.
        let _ = fs::remove_file(&self.0);
    }
}

impl Attributes {
    pub fn of(metadata: &Metadata) -> Self {
        Self {
            owner: Some((metadata.uid(), metadata.gid())),
            mode: metadata.mode() & 0o7777,
        }
    }
}

impl Staged {
    /// Prepares a new text for a file, which keeps its owner and mode. A link
    /// stays one; the file behind it is replaced.
    pub fn text(target: &Path, text: &str, purpose: Purpose) -> Result<Self, Error> {
        let (target, attributes) = match purpose {
            Purpose::Create => (target.into(), None),
            Purpose::Replace => {
                let real = fs::canonicalize(target).map_err(Error::file(target))?;
                let metadata = fs::metadata(&real).map_err(Error::file(target))?;
                (real, Some(Attributes::of(&metadata)))
            }
        };
        let attributes = attributes.unwrap_or(Attributes {
            owner: None,
            mode: NEW_FILE_MODE,
        });
        Self::copy(&target, text.as_bytes(), attributes, purpose)
    }

    /// Prepares a file from `source` and writes it to the disk. It is private
    /// until it is complete.
    pub fn copy(
        target: &Path,
        mut source: impl Read,
        attributes: Attributes,
        purpose: Purpose,
    ) -> Result<Self, Error> {
        let path = private_name(target);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options.open(&path).map_err(Error::file(target))?;
        let temporary = Temporary(path);
        let mut write = || {
            io::copy(&mut source, &mut file)?;
            if let Some((user, group)) = attributes.owner {
                fchown(&file, Some(user), Some(group))?;
            }
            // Set here, where the umask does not count.
            file.set_permissions(Permissions::from_mode(attributes.mode))?;
            file.sync_all()
        };
        write().map_err(Error::file(target))?;
        Ok(Self {
            temporary,
            target: target.into(),
            purpose,
        })
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    pub fn publish(&self) -> io::Result<()> {
        match self.purpose {
            // Unlike renaming, this fails if there is a file by now.
            Purpose::Create => fs::hard_link(self.temporary.path(), &self.target),
            Purpose::Replace => fs::rename(self.temporary.path(), &self.target),
        }
    }

    /// Leaves the file under its private name.
    pub fn keep(self) -> PathBuf {
        self.temporary.keep()
    }
}

/// Publishes several files. If one fails, the error tells which ones are done.
pub fn publish_all(files: &[Staged]) -> Result<(), Error> {
    let targets = || files.iter().map(|file| file.target.clone());
    for (index, file) in files.iter().enumerate() {
        if let Err(source) = file.publish() {
            return Err(partial(
                targets().take(index).collect(),
                Error::file(&file.target)(source),
            ));
        }
    }
    let folders: BTreeSet<_> = files
        .iter()
        .filter_map(|file| file.target.parent())
        .collect();
    for folder in folders {
        sync_folder(folder).map_err(|error| partial(targets().collect(), error))?;
    }
    Ok(())
}

fn partial(published: Vec<PathBuf>, source: Error) -> Error {
    if published.is_empty() {
        return source;
    }
    let source = Box::new(source);
    Error::Partial { published, source }
}

/// Makes the names in a folder survive a power failure.
pub fn sync_folder(folder: &Path) -> Result<(), Error> {
    let synced = File::open(folder).and_then(|folder| folder.sync_all());
    synced.map_err(|source| Error::Unsynced {
        folder: folder.into(),
        source,
    })
}

/// A hidden name beside `path` that nothing else has.
pub fn private_name(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default().as_nanos();
    path.with_file_name(format!(".{name}.caerus-{}-{now:x}.tmp", process::id()))
}
