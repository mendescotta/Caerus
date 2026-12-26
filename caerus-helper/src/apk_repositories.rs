// SPDX-License-Identifier: GPL-3.0-or-later
//! Repositories for APK, in a list of our own. Other lists are never changed.
use crate::files::{self, Purpose, Staged};
use crate::trusted::{Access, Root};
use crate::{Error, apk_keys};
use caerus_core::apk::key::Key;
use caerus_core::apk::repository::Repository;
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

const FOLDER: &str = "/etc/apk";
const LISTS: &str = "/etc/apk/repositories.d";
const LIST: &str = "/etc/apk/repositories.d/caerus.list";
/// Held during every change.
const LOCK: &str = "/etc/apk/.caerus.lock";
const HEADER: &str = "# Managed by Caerus: one repository per line. Edit it from Caerus.\n";
const NOT_OURS: &str = "does not have this repository; edit the file that has it by hand";

/// Problems that do not undo anything.
pub type Warnings = Vec<Error>;

/// Files that are ready but not yet visible.
pub struct Change {
    root: Root,
    /// With its content.
    key: Option<(Staged, Key)>,
    list: Option<Staged>,
    _lock: File,
}

impl Change {
    /// Prepares a new key and repository, each if given and not there yet.
    pub fn add(
        root: &Root,
        repository: Option<Repository>,
        key: Option<Key>,
    ) -> Result<Self, Error> {
        let lock = lock(root)?;
        let key = match key {
            Some(key) => apk_keys::stage(root, &key)?.map(|staged| (staged, key)),
            None => None,
        };
        let list = repository
            .map(|repository| stage_addition(root, repository))
            .transpose()?;
        Ok(Self {
            root: root.clone(),
            key,
            list: list.flatten(),
            _lock: lock,
        })
    }

    pub fn remove(root: &Root, repository: Repository) -> Result<Self, Error> {
        let lock = lock(root)?;
        let not_ours = || Error::refused(LIST, NOT_OURS);
        if !root.join(LISTS).exists() {
            return Err(not_ours());
        }
        root.check_folder(LISTS)?;
        let text = read_list(root)?.ok_or_else(not_ours)?;
        let is_other = |line: &&str| Repository::parse(line) != Some(repository);
        let kept: String = text
            .lines()
            .filter(is_other)
            .map(|line| format!("{line}\n"))
            .collect();
        if kept.lines().count() == text.lines().count() {
            return Err(not_ours());
        }
        let list = Staged::text(&root.join(LIST), &kept, Purpose::Replace)?;
        Ok(Self {
            root: root.clone(),
            key: None,
            list: Some(list),
            _lock: lock,
        })
    }

    /// The key goes first, and is taken back if the list then fails: a key
    /// without its repository would be trusted for nothing.
    pub fn publish(self) -> Result<Warnings, Error> {
        let mut warnings = Warnings::new();
        let mut new_key = None;
        if let Some((staged, key)) = &self.key
            && apk_keys::publish(staged, key.file())?
        {
            new_key = Some(staged.target());
            warnings.extend(files::sync_folder(&self.root.join(apk_keys::FOLDER)).err());
        }
        if let Some(list) = &self.list {
            if let Err(error) = list.publish() {
                let error = Error::file(list.target())(error);
                return Err(match new_key {
                    Some(key) => apk_keys::take_back(key, error),
                    None => error,
                });
            }
            warnings.extend(files::sync_folder(&self.root.join(LISTS)).err());
        }
        Ok(warnings)
    }
}

fn lock(root: &Root) -> Result<File, Error> {
    root.check_folder(FOLDER)?;
    let path = root.join(LOCK);
    let file = root.open(&path, Access::Write)?;
    let file = file.ok_or(Error::refused(&path, "could not be created"))?;
    file.lock().map_err(Error::file(path))?;
    Ok(file)
}

fn read_list(root: &Root) -> Result<Option<String>, Error> {
    let path = root.join(LIST);
    let Some(mut file) = root.open(&path, Access::Read)? else {
        return Ok(None);
    };
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(Error::file(path))?;
    Ok(Some(text))
}

/// `None` if the list has the repository already.
fn stage_addition(root: &Root, repository: Repository) -> Result<Option<Staged>, Error> {
    let folder = root.join(LISTS);
    if fs::symlink_metadata(&folder).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        create_folder(&folder)?;
    }
    root.check_folder(LISTS)?;
    let (mut text, purpose) = match read_list(root)? {
        Some(text) => (text, Purpose::Replace),
        None => (HEADER.into(), Purpose::Create),
    };
    let mut existing = text.lines().filter_map(Repository::parse);
    if existing.any(|other| other == repository) {
        return Ok(None);
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&repository.line());
    text.push('\n');
    Staged::text(&root.join(LIST), &text, purpose).map(Some)
}

/// Never writable by others, not even for a moment, and readable by all
/// whatever the umask is.
fn create_folder(path: &Path) -> Result<(), Error> {
    let mode = 0o755;
    let created = DirBuilder::new().mode(mode).create(path);
    let set = || fs::set_permissions(path, Permissions::from_mode(mode));
    created.and_then(|()| set()).map_err(Error::file(path))
}
