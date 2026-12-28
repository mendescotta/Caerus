// SPDX-License-Identifier: GPL-3.0-or-later
//! Integrates, lists, and removes locally managed AppImages: extracts each
//! one's embedded desktop entry and icon, moves it into `~/Applications`,
//! and writes a `.desktop` file carrying Caerus's own vendor keys so later
//! listing needs no separate state file.

mod extract;
mod extractor;
mod install;
mod integrate;
mod scratch;
#[cfg(test)]
pub(crate) mod tests;

use crate::backend::appimage_desktop::parse_desktop_entry;
use crate::backend::appimage_launch::{self, LaunchOptions};
pub(crate) use extract::has_appimage_magic;
use extract::ICON_EXTENSIONS;
pub use extractor::extraction_runs_the_appimage;
use install::writer_lock;
#[cfg(test)]
pub use integrate::integrate;
use integrate::verify_current_install;
pub use integrate::{integrate_download, integrate_with_consent, set_launch_options};
pub(crate) use integrate::{replace, update_needs_runtime};
pub use scratch::sweep_scratch;
pub(crate) use scratch::{unique_scratch_dir, ScratchGuard};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppImageApp {
    pub desktop_path: PathBuf,
    pub appimage_path: PathBuf,
    pub name: String,
    pub icon_path: Option<PathBuf>,
    pub update_source: String,
    pub version: String,
    /// The release asset this install came from (see
    /// `appimage_update::Release::revision`); empty until Caerus applies an
    /// update.
    pub revision: String,
    /// Extra arguments and environment variables written into the entry's
    /// `Exec=` lines.
    pub launch: LaunchOptions,
    pub(crate) identity: InstallIdentity,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InstallIdentity {
    desktop: Option<FileIdentity>,
    binary: Option<FileIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    inode: u64,
    changed: (i64, i64),
}

impl AppImageApp {
    pub(crate) fn has_binary(&self) -> bool {
        self.identity.binary.is_some()
    }

    pub(crate) fn launch_entry(&self) -> Result<String, String> {
        let (contents, metadata) = read_launcher(&self.desktop_path)
            .ok_or_else(|| format!("{}'s launcher could not be read", self.name))?;
        if self.identity.desktop.as_ref() != Some(&FileIdentity::new(&metadata)) {
            return Err(format!("{}'s launcher changed on disk", self.name));
        }
        Ok(contents)
    }
}

#[cfg(test)]
impl InstallIdentity {
    pub(crate) fn for_fixture(binary: &Path) -> Self {
        Self {
            desktop: None,
            binary: FileIdentity::at(binary),
        }
    }
}

impl FileIdentity {
    fn new(metadata: &std::fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            inode: metadata.ino(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn at(path: &Path) -> Option<Self> {
        let metadata = path.symlink_metadata().ok()?;
        metadata.is_file().then(|| Self::new(&metadata))
    }
}

pub(crate) fn data_home() -> PathBuf {
    crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share")
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn applications_dir() -> PathBuf {
    data_home().join("applications")
}

fn icons_dir() -> PathBuf {
    data_home().join("icons/hicolor/scalable/apps")
}

pub(crate) fn home_applications_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("Applications"),
        |h| PathBuf::from(h).join("Applications"),
    )
}

/// Whether `app`'s recorded binary is one this module could have installed:
/// an absolute, `..`-free path directly inside `~/Applications`, named after
/// the desktop entry's id, and an existing regular file. The desktop file is user
/// editable data, so its path is never trusted for a mutation without this.
fn is_managed_binary(app: &AppImageApp) -> bool {
    let path = &app.appimage_path;
    let id = app
        .desktop_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let root = home_applications_dir();
    path.is_absolute()
        && root.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && path.parent() == Some(root.as_path())
        && !id.is_empty()
        && path.file_stem().and_then(|name| name.to_str()) == Some(id)
        && valid_extension(extension_of(path))
        && FileIdentity::at(path).is_some()
}

fn vendor_key(contents: &str, key: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        // Only space and tab are padding: other Unicode whitespace at the
        // edge of a value (an argument of U+00A0) is part of it.
        let pad = [' ', '\t'];
        (k.trim_matches(pad) == key).then(|| v.trim_matches(pad).to_string())
    })
}

fn valid_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn extension_of(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn find_icon_path(id: &str) -> Option<PathBuf> {
    ICON_EXTENSIONS
        .into_iter()
        .map(|ext| icons_dir().join(format!("{id}.{ext}")))
        .find(|p| p.is_file())
}

/// Opens a launcher without following a symlink or blocking on a FIFO,
/// and reads it if it is a regular file.
fn read_launcher(path: &Path) -> Option<(String, std::fs::Metadata)> {
    use std::os::unix::fs::OpenOptionsExt;
    // A user-editable launcher can be replaced by a symlink, device or FIFO.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents).ok()?;
    Some((contents, metadata))
}

fn read_integrated(path: &Path) -> Option<AppImageApp> {
    let (contents, metadata) = read_launcher(path)?;
    let contents = contents.as_str();
    let appimage_path = PathBuf::from(vendor_key(contents, "X-Caerus-AppImagePath")?);
    let parsed = parse_desktop_entry(contents);
    let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    Some(AppImageApp {
        desktop_path: path.to_path_buf(),
        identity: InstallIdentity {
            desktop: Some(FileIdentity::new(&metadata)),
            binary: FileIdentity::at(&appimage_path),
        },
        appimage_path,
        name: parsed.name.unwrap_or_else(|| id.to_string()),
        icon_path: parsed.icon.and(find_icon_path(id)),
        update_source: vendor_key(contents, "X-Caerus-UpdateSource").unwrap_or_default(),
        version: vendor_key(contents, "X-Caerus-Version").unwrap_or_default(),
        revision: vendor_key(contents, "X-Caerus-AssetRevision").unwrap_or_default(),
        launch: appimage_launch::decode(
            vendor_key(contents, appimage_launch::ARGS_KEY).as_deref(),
            vendor_key(contents, appimage_launch::ENV_KEY).as_deref(),
        ),
    })
}

/// Scans `$XDG_DATA_HOME/applications/*.desktop` for files Caerus wrote
/// (carrying `X-Caerus-AppImagePath`). An entry whose AppImage is gone (a
/// removal that trashed the AppImage but not its launcher, or a file the
/// user deleted by hand) is still listed, so Remove can clean it up.
pub fn list_integrated() -> Vec<AppImageApp> {
    let Ok(entries) = std::fs::read_dir(applications_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("desktop"))
        .filter_map(|e| read_integrated(&e.path()))
        .collect()
}

pub(crate) fn trash_or_delete(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    // `confirm_remove`'s dialog tells the user this moves the file to the
    // trash, so a permanent-delete fallback here would silently do
    // something worse than what was agreed to on a system with no `gio`
    // or no trash support (e.g. some removable media) — report the
    // failure and leave the file in place instead.
    match Command::new("gio").arg("trash").arg(path).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "could not move {} to the trash (gio exited with {status})",
            path.display()
        )),
        Err(e) => Err(format!(
            "could not move {} to the trash: {e}",
            path.display()
        )),
    }
}

/// Removes an integration by moving it to the trash: the AppImage file
/// itself, then its icon, then its desktop entry.
/// There is deliberately no permanent-delete fallback (see
/// `trash_or_delete`); a failure leaves the remaining files in place.
pub fn remove(app: &AppImageApp) -> Result<(), String> {
    let _lock = writer_lock()?;
    verify_current_install(app)?;
    if is_managed_binary(app) {
        return remove_with(app, trash_or_delete);
    }
    // The recorded path is outside what Caerus manages (stale or edited
    // metadata): never trash it, but still let the launcher be cleaned up.
    let mut launcher_only = app.clone();
    launcher_only.appimage_path = PathBuf::new();
    remove_with(&launcher_only, trash_or_delete)
}

/// Keep the launcher until cleanup completes so a reload can find the
/// remaining files after an interrupted removal.
fn remove_with(
    app: &AppImageApp,
    trash: impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    trash(&app.appimage_path)?;
    if let Some(icon) = &app.icon_path {
        trash(icon).map_err(|e| format!("{e}; remove the application again to finish"))?;
    }
    trash(&app.desktop_path).map_err(|e| format!("{e}; remove the application again to finish"))
}
