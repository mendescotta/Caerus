// SPDX-License-Identifier: GPL-3.0-or-later
//! AppImages that something other than Caerus set up: a launcher written by
//! Gear Lever, AppImageLauncher or the app itself, or a file left in one of
//! the usual folders. Caerus lists them and can take one over: it
//! integrates the file like "Add AppImage…" (moving it into
//! `~/Applications` under a Caerus launcher), then points links to the old
//! file at the new one and moves the old launcher and its icon to the trash.
//! Everything here is user-scope and only touches files the scan listed.

mod launchers;
#[cfg(test)]
mod live;
#[cfg(test)]
mod tests;

use crate::backend::appimage::{
    applications_dir, data_home, has_appimage_magic, home_applications_dir, integrate_with_consent,
    list_integrated, trash_or_delete, AppImageApp,
};
use launchers::{
    handler_program, is_hidden, launcher_program, leads_to, main_group_value, names_launcher,
    repoint_handler, unescape_value,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// An AppImage on this computer that Caerus does not manage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForeignAppImage {
    /// The AppImage file itself (links resolved).
    pub path: PathBuf,
    /// The launcher's name, else one made from the file name.
    pub name: String,
    /// The launcher's `Icon=` value, for showing the app.
    pub icon: Option<String>,
    /// Launchers (`.desktop` files) shown in menus that start this
    /// AppImage. Taking it over moves them to the trash: Caerus's launcher
    /// replaces them.
    pub launchers: Vec<PathBuf>,
    /// Hidden launchers (`NoDisplay=true`) that start it, such as the URL
    /// handlers an app registers for signing in. Taking it over keeps them
    /// and points them at the new file, so links they handle still open.
    pub handlers: Vec<PathBuf>,
    /// Icon files those launchers name that sit beside the AppImage (Gear
    /// Lever's `.icons` folder). Taking it over moves them to the trash.
    pub icon_files: Vec<PathBuf>,
    /// Symbolic links to the AppImage in the scanned folders (such as
    /// `~/.local/bin/ladybird`). Taking it over points them at the new file.
    pub links: Vec<PathBuf>,
    /// A launcher that goes to the trash is named as a default
    /// application in `mimeapps.list`; the default has to be chosen again
    /// after taking it over.
    pub is_default_app: bool,
    /// It already sits in `~/Applications`, so taking it over leaves it
    /// there. Worked out by the scan, so `plan` touches no files.
    pub in_destination: bool,
    /// What each file above was when the scan listed it, so taking it over
    /// can tell a file replaced at the same path from the one confirmed.
    pub(crate) stamps: Vec<Option<FileStamp>>,
}

/// A file as the scan saw it: which file (device and inode), its size and
/// when it last changed. The file itself, not what a link leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let m = path.symlink_metadata().ok()?;
        Some(Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
        })
    }
}

impl ForeignAppImage {
    /// What taking it over changes, one line per file, for the confirmation.
    pub fn plan(&self) -> Vec<String> {
        let home_apps = home_applications_dir();
        let mut lines = vec![if self.in_destination {
            format!(
                "Give {} a Caerus launcher (it may be renamed)",
                self.path.display()
            )
        } else {
            format!(
                "Move {} into {} with a Caerus launcher",
                self.path.display(),
                home_apps.display()
            )
        }];
        for link in &self.links {
            lines.push(format!("Point the link {} at the new file", link.display()));
        }
        for handler in &self.handlers {
            lines.push(format!(
                "Point the hidden launcher {} at the new file",
                handler.display()
            ));
        }
        for file in self.launchers.iter().chain(&self.icon_files) {
            lines.push(format!("Move {} to the trash", file.display()));
        }
        if self.is_default_app {
            lines.push(
                "It is a default application: choose it again as the default afterwards"
                    .to_string(),
            );
        }
        lines
    }

    /// The AppImage and every file the scan listed around it.
    fn listed_files(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.path)
            .chain(&self.launchers)
            .chain(&self.handlers)
            .chain(&self.icon_files)
            .chain(&self.links)
    }

    /// The same files, and each is still the file it was when listed.
    fn same_files(&self, other: &Self) -> bool {
        self.launchers == other.launchers
            && self.handlers == other.handlers
            && self.icon_files == other.icon_files
            && self.links == other.links
            && self.stamps == other.stamps
    }
}

/// Where to look.
pub struct Places {
    /// Where taking an AppImage over puts it (`~/Applications`).
    pub destination: PathBuf,
    /// The launchers' directory (`$XDG_DATA_HOME/applications`).
    pub applications: PathBuf,
    /// Folders whose AppImages (and links to AppImages) are listed, not
    /// searched recursively.
    pub folders: Vec<PathBuf>,
    /// `mimeapps.list` files that may name a launcher as a default.
    pub mimeapps: Vec<PathBuf>,
    /// Icon theme folders (`$XDG_DATA_HOME/icons`, `~/.icons`): icons in
    /// them may be shared, so they are never trashed.
    pub icon_themes: Vec<PathBuf>,
}

impl Places {
    /// `~/Applications`, `~/AppImages` (Gear Lever), `~/.local/bin` and
    /// `~/Downloads`.
    pub fn user() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute());
        let in_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        let config = crate::backend::user_dirs::xdg_home("XDG_CONFIG_HOME", ".config");
        let applications = applications_dir();
        let mut folders = vec![home_applications_dir()];
        folders.extend(in_home("AppImages"));
        folders.extend(in_home(".local/bin"));
        folders.extend(in_home("Downloads"));
        let mut mimeapps: Vec<PathBuf> = config
            .map(|c| c.join("mimeapps.list"))
            .into_iter()
            .collect();
        mimeapps.push(data_home().join("applications/mimeapps.list"));
        let mut icon_themes = vec![data_home().join("icons")];
        icon_themes.extend(in_home(".icons"));
        Self {
            destination: home_applications_dir(),
            applications,
            folders,
            mimeapps,
            icon_themes,
        }
    }
}

/// The AppImages Caerus does not manage, by name. Fails when a folder it
/// looks in exists but cannot be read: a partial list could leave
/// launchers and links behind when one is taken over.
pub fn scan_user() -> Result<Vec<ForeignAppImage>, String> {
    let managed: Vec<PathBuf> = list_integrated()
        .iter()
        .filter_map(|app| app.appimage_path.canonicalize().ok())
        .collect();
    scan(&Places::user(), &managed)
}

/// The AppImages under `places` that are not in `managed` (resolved paths
/// of the AppImages Caerus manages), by name. A missing folder counts as
/// empty; one that cannot be read is an error.
pub fn scan(places: &Places, managed: &[PathBuf]) -> Result<Vec<ForeignAppImage>, String> {
    let mut found: BTreeMap<PathBuf, ForeignAppImage> = BTreeMap::new();
    let destination = places.destination.canonicalize().ok();
    let icon_themes: Vec<PathBuf> = places
        .icon_themes
        .iter()
        .filter_map(|dir| dir.canonicalize().ok())
        .collect();
    let in_destination = |real: &Path| {
        real.parent()
            .is_some_and(|dir| dir == places.destination || destination.as_deref() == Some(dir))
    };
    // The AppImage `path` leads to, added to `found`, unless Caerus manages
    // it or it is not an AppImage.
    let entry = |found: &mut BTreeMap<PathBuf, ForeignAppImage>, path: &Path| {
        let real = path.canonicalize().ok()?;
        if !real.is_file() || managed.contains(&real) || !has_appimage_magic(&real) {
            return None;
        }
        Some(
            found
                .entry(real.clone())
                .or_insert_with(|| ForeignAppImage {
                    in_destination: in_destination(&real),
                    path: real,
                    ..ForeignAppImage::default()
                })
                .path
                .clone(),
        )
    };
    let mut launcher_entries = Vec::new();
    for launcher in sorted_entries(&places.applications)? {
        if launcher.extension().and_then(|e| e.to_str()) != Some("desktop")
            || !launcher.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&launcher) else {
            continue;
        };
        if main_group_value(&contents, "X-Caerus-AppImagePath").is_some() {
            continue;
        }
        let program = launcher_program(&contents);
        let Some(real) = program.and_then(|p| entry(&mut found, Path::new(&p))) else {
            continue;
        };
        launcher_entries.push((real, launcher, contents));
    }
    for folder in &places.folders {
        for path in sorted_entries(folder)? {
            let is_link = path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink());
            if let Some(real) = entry(&mut found, &path) {
                if let Some(app) = found.get_mut(&real).filter(|_| is_link) {
                    app.links.push(path);
                }
            }
        }
    }
    let defaults: String = places
        .mimeapps
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect::<Vec<_>>()
        .join("\n");
    for (real, launcher, contents) in launcher_entries {
        let Some(app) = found.get_mut(&real) else {
            continue;
        };
        let hidden = is_hidden(&contents);
        // A menu launcher's name wins over a hidden handler's.
        if app.name.is_empty() || (!hidden && app.launchers.is_empty()) {
            if let Some(name) = main_group_value(&contents, "Name") {
                app.name = unescape_value(&name);
            }
        }
        if hidden {
            app.handlers.push(launcher);
            continue;
        }
        let icon = main_group_value(&contents, "Icon").map(|i| unescape_value(&i));
        // Only an icon file kept beside the AppImage, or in a hidden folder
        // beside it (Gear Lever's `.icons`), goes with it. Icons in other
        // folders (`~/Pictures` beside an AppImage in the home folder) and
        // theme icons may be shared, even when the AppImage sits above a
        // theme folder.
        let icon_file = icon
            .as_deref()
            .map(Path::new)
            .filter(|p| p.is_absolute() && p.symlink_metadata().is_ok_and(|m| m.is_file()))
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| {
                let dir = real.parent();
                let folder = p.parent();
                let hidden_folder = folder.is_some_and(|f| {
                    f.parent() == dir
                        && f.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with('.'))
                });
                (folder == dir || hidden_folder)
                    && !icon_themes.iter().any(|theme| p.starts_with(theme))
            });
        if let Some(file) = icon_file {
            if !app.icon_files.contains(&file) {
                app.icon_files.push(file);
            }
        }
        if app.icon.is_none() {
            app.icon = icon;
        }
        if let Some(file_name) = launcher.file_name().and_then(|n| n.to_str()) {
            app.is_default_app |= names_launcher(&defaults, file_name);
        }
        app.launchers.push(launcher);
    }
    let mut apps: Vec<ForeignAppImage> = found
        .into_values()
        .map(|mut app| {
            if app.name.trim().is_empty() {
                app.name = name_from_file(&app.path);
            }
            app.stamps = app.listed_files().map(|p| FileStamp::of(p)).collect();
            app
        })
        .collect();
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    Ok(apps)
}

/// The result of taking an AppImage over.
pub struct Adopted {
    pub app: AppImageApp,
    /// Steps after the integration that failed; the app works regardless.
    pub warnings: Vec<String>,
}

/// Takes `found` over (see the module documentation). The scan is repeated
/// first, and nothing happens unless it still lists exactly the files the
/// user confirmed. `allow_runtime` is consent to run the AppImage to read
/// its launcher, when nothing else can.
pub fn adopt(found: &ForeignAppImage, allow_runtime: bool) -> Result<Adopted, String> {
    let current = scan_user()?
        .into_iter()
        .find(|app| app.path == found.path)
        .ok_or_else(|| format!("{} is no longer there", found.path.display()))?;
    if !current.same_files(found) {
        return Err(format!(
            "The files around {} changed since they were listed; look again and retry.",
            found.name
        ));
    }
    let mut warnings = Vec::new();
    let handlers: Vec<(&PathBuf, String)> = found
        .handlers
        .iter()
        .filter_map(|handler| match handler_program(handler, &found.path) {
            Ok(program) => Some((handler, program)),
            Err(e) => {
                warnings.push(e);
                None
            }
        })
        .collect();
    let app = integrate_with_consent(&found.path, allow_runtime)?;
    for link in &found.links {
        if let Err(e) = repoint_link(link, &found.path, &app.appimage_path) {
            warnings.push(e);
        }
    }
    for (handler, program) in handlers {
        if let Err(e) = repoint_handler(handler, &program, &app.appimage_path) {
            warnings.push(e);
        }
    }
    for file in found.launchers.iter().chain(&found.icon_files) {
        if let Err(e) = trash_or_delete(file) {
            warnings.push(e);
        }
    }
    Ok(Adopted { app, warnings })
}

/// Points the symbolic link `link`, which resolved to `old`, at `new`. The
/// new link is made beside it and renamed over it, so `link` never goes
/// missing.
fn repoint_link(link: &Path, old: &Path, new: &Path) -> Result<(), String> {
    let still_ours = link
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
        && std::fs::read_link(link).is_ok_and(|target| {
            let target = if target.is_absolute() {
                target
            } else {
                link.parent().unwrap_or(Path::new("/")).join(target)
            };
            leads_to(&target, old)
        });
    if !still_ours {
        return Err(format!(
            "left {} alone: it no longer links to {}",
            link.display(),
            old.display()
        ));
    }
    let name = link.file_name().and_then(|n| n.to_str()).unwrap_or("link");
    let temp = link.with_file_name(format!(".{name}.caerus-{}", std::process::id()));
    // Usually there is none; if one stays, making the link fails.
    let _ = std::fs::remove_file(&temp);
    std::os::unix::fs::symlink(new, &temp)
        .and_then(|()| std::fs::rename(&temp, link))
        .map_err(|e| {
            // A left-over link does no harm.
            let _ = std::fs::remove_file(&temp);
            format!(
                "could not point {} at {}: {e}",
                link.display(),
                new.display()
            )
        })
}

/// The entries of `dir`, sorted; none when it does not exist.
fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let failed = |e: std::io::Error| format!("could not read {}: {e}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(failed(e)),
    };
    let mut paths = entries
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed)?;
    paths.sort();
    Ok(paths)
}

/// A readable name from a file name: `tiled.appimage` → `tiled`,
/// `OpenHuman_0.64.15_amd64.AppImage` → `OpenHuman 0.64.15 amd64`.
fn name_from_file(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("AppImage");
    stem.replace('_', " ")
}
