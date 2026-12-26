// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Error;
use crate::files::{self, Purpose, Staged};
use caerus_core::xbps_conf::{self, Change};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Where repositories that are added go.
const OWN_FILE: &str = "90-caerus.conf";
const LOCK_FILE: &str = ".caerus.lock";

pub struct Folders {
    pub local: PathBuf,
    /// A local file of the same name hides one in here.
    pub vendor: PathBuf,
}

impl Folders {
    pub fn system() -> Self {
        Self {
            local: "/etc/xbps.d".into(),
            vendor: "/usr/share/xbps.d".into(),
        }
    }

    pub fn add(&self, url: &str) -> Result<(), Error> {
        let _lock = self.lock()?;
        let path = self.local.join(OWN_FILE);
        let (text, purpose) = match fs::read_to_string(&path) {
            Ok(text) => (text, Purpose::Replace),
            Err(error) if error.kind() == ErrorKind::NotFound => (String::new(), Purpose::Create),
            Err(error) => return Err(Error::file(path)(error)),
        };
        match xbps_conf::add(&text, url) {
            Some(text) => files::publish_all(&[Staged::text(&path, &text, purpose)?]),
            None => Ok(()),
        }
    }

    /// Changes a repository in every file that has it, or in none.
    pub fn change(&self, url: &str, change: Change) -> Result<(), Error> {
        let _lock = self.lock()?;
        let mut staged = Vec::new();
        // A link and its target are the same file.
        let mut seen = BTreeSet::new();
        for path in conf_files(&self.local)? {
            if let Some(text) = xbps_conf::change(&read(&path)?, url, change)
                && seen.insert(fs::canonicalize(&path).map_err(Error::file(&path))?)
            {
                staged.push(Staged::text(&path, &text, Purpose::Replace)?);
            }
        }
        if change == Change::Disable {
            staged.extend(self.override_vendor(url)?);
        }
        files::publish_all(&staged)
    }

    /// Copies of the vendor's files without the repository. Files that are
    /// hidden already do not matter.
    fn override_vendor(&self, url: &str) -> Result<Vec<Staged>, Error> {
        let mut staged = Vec::new();
        for path in conf_files(&self.vendor)? {
            let text = xbps_conf::change(&read(&path)?, url, Change::Disable);
            let local = self.local.join(path.file_name().unwrap_or_default());
            if let Some(text) = text
                && !local.exists()
            {
                staged.push(Staged::text(&local, &text, Purpose::Create)?);
            }
        }
        Ok(staged)
    }

    /// Held until it is dropped.
    fn lock(&self) -> Result<File, Error> {
        let path = self.local.join(LOCK_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let file = options.open(&path).map_err(Error::file(&path))?;
        file.lock().map_err(Error::file(&path))?;
        Ok(file)
    }
}

fn read(path: &Path) -> Result<String, Error> {
    fs::read_to_string(path).map_err(Error::file(path))
}

fn conf_files(folder: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(folder).map_err(Error::file(folder))? {
        let path = entry.map_err(Error::file(folder))?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".conf") && !name.starts_with('.') {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}
