// SPDX-License-Identifier: GPL-3.0-or-later
//! Keys that APK trusts. An existing one is never replaced.
use crate::Error;
use crate::files::{Attributes, NEW_FILE_MODE, Purpose, Staged};
use crate::trusted::{self, Root};
use caerus_core::apk::key::{self, Key};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

pub const FOLDER: &str = "/etc/apk/keys";
/// APK reads this folder too, but not a key that the first one also has.
const VENDOR_FOLDER: &str = "/lib/apk/keys";
const OTHER_KEY: &str = "already exists with different content; it was not replaced";

/// Prepares a key, or returns `None` if APK trusts it already.
pub(crate) fn stage(root: &Root, key: &Key) -> Result<Option<Staged>, Error> {
    root.check_folder(FOLDER)?;
    let target = root.join(FOLDER).join(key.name());
    let is_ours = trusted::regular_file(&target)?.is_some();
    let vendor = root.join(VENDOR_FOLDER).join(key.name());
    let is_vendors = is_vendor_key(&vendor)?;
    for (path, exists) in [(&vendor, is_vendors), (&target, is_ours)] {
        if exists && !has_content(path, key.file())? {
            return Err(Error::refused(path, OTHER_KEY));
        }
    }
    if is_ours || is_vendors {
        return Ok(None);
    }
    let attributes = Attributes {
        owner: None,
        mode: NEW_FILE_MODE,
    };
    Staged::copy(&target, key.file(), attributes, Purpose::Create).map(Some)
}

/// Whether the key is new, and not one that appeared in the meantime.
pub(crate) fn publish(key: &Staged, content: &[u8]) -> Result<bool, Error> {
    let path = key.target();
    match key.publish() {
        Ok(()) => Ok(true),
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(Error::file(path)(error)),
        Err(_) if trusted::regular_file(path)?.is_some() && has_content(path, content)? => {
            Ok(false)
        }
        Err(_) => Err(Error::refused(path, OTHER_KEY)),
    }
}

/// Removes a key that was just published, because of `source`.
pub(crate) fn take_back(key: &Path, source: Error) -> Error {
    let source = Box::new(source);
    let key = key.to_path_buf();
    match fs::remove_file(&key) {
        Ok(()) => Error::KeyTakenBack { source, key },
        Err(_) => Error::Partial {
            published: vec![key],
            source,
        },
    }
}

/// The vendor may link to its keys. A link to nothing still takes the name.
fn is_vendor_key(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        found => found.map_err(Error::file(path))?,
    };
    let is_file = fs::metadata(path).map_err(Error::file(path))?.is_file();
    is_file
        .then_some(true)
        .ok_or_else(|| Error::refused(path, "is not a regular file"))
}

fn has_content(path: &Path, content: &[u8]) -> Result<bool, Error> {
    let mut existing = Vec::new();
    let limit = u64::try_from(key::MAX_BYTES).unwrap_or(u64::MAX);
    let read = File::open(path).and_then(|file| file.take(limit + 1).read_to_end(&mut existing));
    read.map_err(Error::file(path))?;
    Ok(existing == content)
}
