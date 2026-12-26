// SPDX-License-Identifier: GPL-3.0-or-later
use super::{CHANGED, Pending, beside, has_content, is_unchanged, save};
use crate::Error;
use crate::files::{self, Attributes, Purpose, Staged, Temporary};
use crate::trusted::{self, Root};
use caerus_core::pending::Identity;
use std::fs::{self, File};
use std::path::PathBuf;

const WRITABLE: &str = "has group/world-writable permissions or an ACL; merge it manually";
const DISPLACED: &str = "was changed while it was being replaced; the version that was \
                         replaced is saved as";
const NO_BACKUP: &str = "could not be kept as a backup; the previous version is saved as";

/// A new version that is ready to take the place of the base.
pub struct Replacement {
    pending: Pending,
    new: Staged,
    old: Option<Old>,
}

/// The base as it was reviewed, with a copy of it.
struct Old {
    reviewed: Identity,
    copy: Staged,
}

/// A new version that is in place, with things left to do.
pub struct Installed {
    pending: Pending,
    /// The old copy, and the file that was replaced.
    old: Option<(Old, Temporary)>,
}

impl Replacement {
    pub fn stage(root: &Root, pending: Pending, reviewed: Option<Identity>) -> Result<Self, Error> {
        root.check(&pending.path, &pending.metadata)?;
        if !is_unchanged(&pending.base, reviewed)? {
            return Err(Error::refused(&pending.base, CHANGED));
        }
        let base = trusted::regular_file(&pending.base)?;
        let attributes = Attributes::of(base.as_ref().unwrap_or(&pending.metadata));
        // An ACL shows as such a mode. It cannot be copied, and the mode alone
        // would let in more users than the ACL did.
        if attributes.mode & 0o022 != 0 {
            return Err(Error::refused(&pending.base, WRITABLE));
        }
        let old = match reviewed {
            Some(reviewed) => Some(Old::copy(&pending, reviewed, attributes)?),
            None => None,
        };
        let purpose = match reviewed {
            Some(_) => Purpose::Replace,
            None => Purpose::Create,
        };
        let new = Staged::copy(&pending.base, &pending.file, attributes, purpose)?;
        Ok(Self { pending, new, old })
    }

    /// Checks that what was copied is still what was reviewed.
    pub fn check(&self) -> Result<(), Error> {
        self.pending.check()?;
        let reviewed = self.old.as_ref().map(|old| old.reviewed);
        if is_unchanged(&self.pending.base, reviewed)? {
            return Ok(());
        }
        Err(Error::refused(&self.pending.base, CHANGED))
    }

    pub fn publish(self) -> Result<Installed, Error> {
        let base = &self.pending.base;
        // The base gets a second name, to tell afterwards whether it was still
        // the reviewed one.
        let old = match self.old {
            Some(old) => {
                let link = files::private_name(base);
                fs::hard_link(base, &link).map_err(Error::file(base))?;
                Some((old, Temporary::new(link)))
            }
            None => None,
        };
        self.new.publish().map_err(Error::file(base))?;
        Ok(Installed {
            pending: self.pending,
            old,
        })
    }
}

impl Old {
    /// A copy, because a link would change the state of the base.
    fn copy(pending: &Pending, reviewed: Identity, attributes: Attributes) -> Result<Self, Error> {
        let base = &pending.base;
        let target = beside(base, ".caerus-old");
        trusted::regular_file(&target)?;
        let file = File::open(base).map_err(Error::file(base))?;
        let metadata = file.metadata().map_err(Error::file(base))?;
        trusted::check_same(base, &metadata)?;
        let copy = Staged::copy(&target, &file, attributes, Purpose::Replace)?;
        Ok(Self { reviewed, copy })
    }

    /// Returns where the backup is.
    fn publish(self) -> Result<PathBuf, PathBuf> {
        let target = self.copy.target().to_path_buf();
        match self.copy.publish() {
            Ok(()) => Ok(target),
            // The only copy left of what was there.
            Err(_) => Err(self.copy.keep()),
        }
    }
}

impl Installed {
    /// Keeps the old version and deletes the pending file. The new version is
    /// in place, so a problem stops nothing here.
    pub fn finish(self) -> Result<String, Error> {
        let base = self.pending.base.clone();
        let path = self.pending.path.display().to_string();
        let mut problems = Vec::new();
        let mut saved = |reason, place| {
            let path = base.clone();
            problems.push(Error::Saved {
                path,
                reason,
                place,
            });
        };
        let mut backup = None;
        if let Some((old, replaced)) = self.old {
            if !has_content(replaced.path(), &old.reviewed) {
                saved(DISPLACED, save(replaced, &base));
            }
            match old.publish() {
                Ok(place) => backup = Some(place),
                Err(place) => saved(NO_BACKUP, place),
            }
        }
        let deleted = self
            .pending
            .capture()
            .and_then(|captured| captured.delete());
        problems.extend(deleted.err());
        if !problems.is_empty() {
            return Err(Error::Unfinished {
                installed: base,
                problems,
            });
        }
        let old = match backup {
            Some(backup) => format!("; previous file kept as {}", backup.display()),
            None => " (there was no previous file)".into(),
        };
        Ok(format!("installed {path} as {}{old}", base.display()))
    }
}
