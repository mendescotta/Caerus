//! AppImages that something other than Caerus set up: a launcher written by
//! Gear Lever, AppImageLauncher or the app itself, or a file left in one of
//! the usual folders. Caerus lists them and can take one over: it
//! integrates the file like "Add AppImage…" (moving it into
//! `~/Applications` under a Caerus launcher), then points links to the old
//! file at the new one and moves the old launcher and its icon to the trash.
//! Everything here is user-scope and only touches files the scan listed.

use crate::backend::appimage::{
    applications_dir, data_home, has_appimage_magic, home_applications_dir, integrate_with_consent,
    list_integrated, trash_or_delete, AppImageApp,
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
                if is_link {
                    found.get_mut(&real).expect("just added").links.push(path);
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
        let app = found.get_mut(&real).expect("added with its launcher");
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

/// The absolute program a launcher starts (from `Exec=`, else `TryExec=`).
fn launcher_program(contents: &str) -> Option<String> {
    let exec =
        main_group_value(contents, "Exec").and_then(|value| exec_program(&unescape_value(&value)));
    let try_exec = main_group_value(contents, "TryExec").map(|value| unescape_value(&value));
    [exec, try_exec]
        .into_iter()
        .flatten()
        .find(|program| Path::new(program).is_absolute())
}

/// Whether `path` names `old` (a resolved path), even after `old` has been
/// moved away: its folder is resolved instead of the file.
fn leads_to(path: &Path, old: &Path) -> bool {
    path == old
        || path.canonicalize().ok().as_deref() == Some(old)
        || match (path.parent().map(Path::canonicalize), path.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name) == old,
            _ => false,
        }
}

/// `NoDisplay=true` or `Hidden=true`: not shown in menus.
fn is_hidden(contents: &str) -> bool {
    ["NoDisplay", "Hidden"]
        .iter()
        .any(|key| main_group_value(contents, key).is_some_and(|v| v.trim() == "true"))
}

/// The program the hidden launcher `handler` names that leads to `old`,
/// read while `old` is still there: the program can be a link to it from
/// a folder the scan does not look in, which stops leading anywhere once
/// `old` is moved.
fn handler_program(handler: &Path, old: &Path) -> Result<String, String> {
    let contents = std::fs::read_to_string(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?;
    launcher_program(&contents)
        .filter(|p| leads_to(Path::new(p), old))
        .ok_or_else(|| {
            format!(
                "left {} alone: it no longer starts {}",
                handler.display(),
                old.display()
            )
        })
}

/// Points the hidden launcher `handler`, which started `program` (from
/// `handler_program`), at `new`: its `Exec=` and `TryExec=` lines name the
/// new file instead. Written to a file beside it and renamed over it.
fn repoint_handler(handler: &Path, program: &str, new: &Path) -> Result<(), String> {
    let contents = std::fs::read_to_string(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?;
    if launcher_program(&contents).as_deref() != Some(program) {
        return Err(format!(
            "left {} alone: it no longer starts {program}",
            handler.display()
        ));
    }
    // Inside double quotes only `"`, `` ` ``, `$` and `\` need escaping;
    // unquoted, the desktop-entry spec reserves more.
    let quoted = contents.contains(&format!("\"{program}\""));
    let reserved: &[char] = if quoted {
        &['"', '`', '$', '\\', '\n']
    } else {
        &[
            '"', '`', '$', '\\', '\n', ' ', '\t', '\'', '>', '<', '~', '|', '&', ';', '*', '?',
            '#', '(', ')',
        ]
    };
    let new_text = new.to_str().filter(|n| !n.contains(reserved));
    let Some(new_text) = new_text else {
        return Err(format!(
            "left {} alone: {} needs quoting",
            handler.display(),
            new.display()
        ));
    };
    let mut changed = false;
    let rewritten: Vec<String> = contents
        .lines()
        .map(|line| {
            let rewritten = line.split_once('=').and_then(|(key, value)| {
                matches!(key.trim(), "Exec" | "TryExec")
                    .then(|| replace_program(value, program, new_text))
                    .flatten()
                    .map(|value| format!("{key}={value}"))
            });
            changed |= rewritten.is_some();
            rewritten.unwrap_or_else(|| line.to_string())
        })
        .collect();
    if !changed {
        return Err(format!(
            "left {} alone: its Exec line could not be rewritten",
            handler.display()
        ));
    }
    let mut text = rewritten.join("\n");
    text.push('\n');
    let name = handler
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("entry");
    let temp = handler.with_file_name(format!(".{name}.caerus-{}", std::process::id()));
    // The new file keeps the handler's permissions (some are executable,
    // which file managers ask for before trusting a launcher).
    let permissions = std::fs::metadata(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?
        .permissions();
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::set_permissions(&temp, permissions))
        .and_then(|()| std::fs::rename(&temp, handler))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("could not update {}: {e}", handler.display())
        })
}

/// `value` (an `Exec=` or `TryExec=` value) with its first whole argument
/// that is `program`, bare or in double quotes, replaced by `new`: that is
/// the program it starts, since `env` options and `NAME=value` assignments
/// before it are not whole arguments equal to an absolute path. Later
/// arguments that contain the same text (`--profile=/a/app-profile`, or
/// `/a/app` passed again) stay as they are.
fn replace_program(value: &str, program: &str, new: &str) -> Option<String> {
    let at_start = |i: usize| {
        value[..i]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    };
    let at_end = |i: usize| value[i..].chars().next().is_none_or(char::is_whitespace);
    value.match_indices(program).find_map(|(start, _)| {
        let end = start + program.len();
        let whole = (at_start(start) && at_end(end))
            || (start > 0
                && value[..start].ends_with('"')
                && at_start(start - 1)
                && value[end..].starts_with('"')
                && at_end(end + 1));
        whole.then(|| format!("{}{new}{}", &value[..start], &value[end..]))
    })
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
    let _ = std::fs::remove_file(&temp);
    std::os::unix::fs::symlink(new, &temp)
        .and_then(|()| std::fs::rename(&temp, link))
        .map_err(|e| {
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

/// A key's raw value in the `[Desktop Entry]` group (not localized).
fn main_group_value(contents: &str, key: &str) -> Option<String> {
    let mut in_main = false;
    for line in contents.lines() {
        let line = line.trim_start();
        if line.starts_with('[') {
            in_main = line.trim_end() == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim_end() == key {
                return Some(v.trim_start().to_string());
            }
        }
    }
    None
}

/// Undoes the desktop-entry string escapes (`\s`, `\n`, `\t`, `\r`, `\\`).
fn unescape_value(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits an `Exec=` value (string escapes already undone) into arguments,
/// following its quoting rules.
fn exec_args(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                started = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => current.extend(chars.next()),
                        other => current.push(other),
                    }
                }
            }
            ' ' | '\t' => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            other => {
                started = true;
                current.push(other);
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// The program an `Exec=` line starts, looking through `env` and its
/// `NAME=value` assignments (Gear Lever writes `env DESKTOPINTEGRATION=1
/// /path/App.appimage %F`).
fn exec_program(exec: &str) -> Option<String> {
    let args = exec_args(exec);
    let mut rest = args.iter().peekable();
    if rest
        .peek()
        .is_some_and(|first| matches!(first.as_str(), "env" | "/usr/bin/env" | "/bin/env"))
    {
        rest.next();
        while let Some(arg) = rest.peek() {
            if arg.as_str() == "--" {
                rest.next();
                break;
            }
            if matches!(arg.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
                // These take the next argument as their value.
                rest.next();
                rest.next();
            } else if arg.starts_with('-') || (arg.contains('=') && !arg.starts_with('/')) {
                rest.next();
            } else {
                break;
            }
        }
    }
    rest.next().cloned()
}

/// Whether a `mimeapps.list` text names `launcher` (a file name).
fn names_launcher(mimeapps: &str, launcher: &str) -> bool {
    mimeapps.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(_, values)| values.split(';').any(|value| value.trim() == launcher))
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "caerus-foreign-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Test builds accept a `#!` script as an AppImage.
    fn appimage(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    }

    #[test]
    fn exec_lines_name_their_program_through_env_and_quotes() {
        assert_eq!(
            exec_program("env DESKTOPINTEGRATION=1 /home/u/AppImages/tiled.appimage %F").as_deref(),
            Some("/home/u/AppImages/tiled.appimage")
        );
        assert_eq!(
            exec_program(r#""/home/u/My Apps/App.AppImage" %U"#).as_deref(),
            Some("/home/u/My Apps/App.AppImage")
        );
        assert_eq!(
            exec_program("env -u X -- /a/b.AppImage").as_deref(),
            Some("/a/b.AppImage")
        );
        assert_eq!(exec_program("firefox %u").as_deref(), Some("firefox"));
        assert_eq!(unescape_value(r"/a\sb\\c"), r"/a b\c");
    }

    #[test]
    fn the_main_group_wins_over_actions() {
        let entry = "[Desktop Action new]\nName=New Window\nExec=/x\n\
                     [Desktop Entry]\nName=Ladybird\nExec=/app\n";
        assert_eq!(main_group_value(entry, "Name").as_deref(), Some("Ladybird"));
        assert_eq!(main_group_value(entry, "Exec").as_deref(), Some("/app"));
    }

    #[test]
    fn the_scan_finds_foreign_launchers_folders_and_links() {
        let root = temp_dir("scan");
        let applications = root.join("share/applications");
        let gear = root.join("AppImages");
        let home_apps = root.join("Applications");
        let bin = root.join("bin");
        let downloads = root.join("Downloads");
        for dir in [&applications, &bin, &downloads] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Gear Lever: a launcher through env, an icon in .icons.
        appimage(&gear.join("tiled.appimage"));
        std::fs::create_dir_all(gear.join(".icons")).unwrap();
        std::fs::write(gear.join(".icons/tiled"), "png").unwrap();
        std::fs::write(
            applications.join("tiled.desktop"),
            format!(
                "[Desktop Entry]\nName=Tiled\nIcon={icons}/tiled\n\
                 Exec=env DESKTOPINTEGRATION=1 {app} %F\n",
                icons = gear.join(".icons").display(),
                app = gear.join("tiled.appimage").display()
            ),
        )
        .unwrap();
        // A manual install: its own launcher, a link in bin, a default app.
        let ladybird = home_apps.join("ladybird-2026.48.1-Linux-x86_64.AppImage");
        appimage(&ladybird);
        std::fs::write(
            applications.join("org.ladybird.Ladybird.desktop"),
            format!(
                "[Desktop Entry]\nName=Ladybird\nIcon=org.ladybird.Ladybird\nExec={} %U\n",
                ladybird.display()
            ),
        )
        .unwrap();
        std::os::unix::fs::symlink(&ladybird, bin.join("ladybird")).unwrap();
        // Its hidden sign-in handler stays and follows the file.
        std::fs::write(
            applications.join("ladybird-handler.desktop"),
            format!(
                "[Desktop Entry]\nName=Ladybird\nNoDisplay=true\n\
                 MimeType=x-scheme-handler/lady\nExec=\"{}\" %u\n",
                ladybird.display()
            ),
        )
        .unwrap();
        let mimeapps = root.join("mimeapps.list");
        std::fs::write(
            &mimeapps,
            "[Default Applications]\nx-scheme-handler/https=org.ladybird.Ladybird.desktop;\n",
        )
        .unwrap();
        // A loose download, one Caerus manages, and things to skip.
        appimage(&downloads.join("OpenHuman_0.64.15_amd64.AppImage"));
        let managed = home_apps.join("vectorcraft.AppImage");
        appimage(&managed);
        std::fs::write(
            applications.join("vectorcraft.desktop"),
            format!(
                "[Desktop Entry]\nName=VectorCraft\nExec={0}\nX-Caerus-AppImagePath={0}\n",
                managed.display()
            ),
        )
        .unwrap();
        std::fs::write(downloads.join("notes.txt"), "not an AppImage").unwrap();
        // An AppImage in the home folder itself, found by its launchers,
        // whose icons are in theme folders below it: those stay.
        let loose_app = root.join("Loose.AppImage");
        appimage(&loose_app);
        let theme_icons = [
            root.join(".icons/loose.png"),
            root.join("share/icons/hicolor/256x256/apps/loose.png"),
            root.join("Pictures/loose.png"),
        ];
        for (n, icon) in theme_icons.iter().enumerate() {
            std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
            std::fs::write(icon, "png").unwrap();
            std::fs::write(
                applications.join(format!("loose{n}.desktop")),
                format!(
                    "[Desktop Entry]\nName=Loose\nIcon={}\nExec={}\n",
                    icon.display(),
                    loose_app.display()
                ),
            )
            .unwrap();
        }
        std::fs::write(
            applications.join("firefox.desktop"),
            "[Desktop Entry]\nName=Firefox\nExec=firefox %u\n",
        )
        .unwrap();

        let places = Places {
            destination: home_apps.clone(),
            applications,
            folders: vec![
                home_apps.clone(),
                gear.clone(),
                bin.clone(),
                downloads.clone(),
            ],
            mimeapps: vec![mimeapps],
            icon_themes: vec![root.join("share/icons"), root.join(".icons")],
        };
        let managed = vec![managed.canonicalize().unwrap()];
        let found = scan(&places, &managed).unwrap();
        let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            ["Ladybird", "Loose", "OpenHuman 0.64.15 amd64", "Tiled"]
        );

        let lady = &found[0];
        assert_eq!(lady.path, ladybird.canonicalize().unwrap());
        assert_eq!(lady.links, [bin.join("ladybird")]);
        assert!(lady.icon_files.is_empty(), "theme icons are left alone");
        assert!(lady.is_default_app);
        assert_eq!(
            lady.launchers,
            [places.applications.join("org.ladybird.Ladybird.desktop")]
        );
        assert_eq!(
            lady.handlers,
            [places.applications.join("ladybird-handler.desktop")]
        );
        let in_home = &found[1];
        assert_eq!(in_home.launchers.len(), 3);
        assert!(
            in_home.icon_files.is_empty(),
            "theme icons and other folders' icons are left alone"
        );
        let tiled = &found[3];
        assert_eq!(tiled.launchers, [places.applications.join("tiled.desktop")]);
        assert_eq!(
            tiled.icon_files,
            [gear.join(".icons/tiled").canonicalize().unwrap()]
        );
        assert!(!tiled.is_default_app);
        let loose = &found[2];
        assert!(loose.launchers.is_empty() && loose.links.is_empty());
        assert!(lady.in_destination && !loose.in_destination && !tiled.in_destination);
        assert_eq!(loose.plan().len(), 1);

        // A file replaced at the same path is not the one listed.
        let again = scan(&places, &managed).unwrap();
        assert!(again[0].same_files(lady) && again[3].same_files(tiled));
        let launcher = places.applications.join("tiled.desktop");
        let text = std::fs::read_to_string(&launcher).unwrap();
        std::fs::remove_file(&launcher).unwrap();
        std::fs::write(&launcher, text).unwrap();
        let replaced = scan(&places, &managed).unwrap();
        assert_eq!(replaced[3].launchers, tiled.launchers);
        assert!(!replaced[3].same_files(tiled));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME and uses gio trash; run with --ignored --test-threads=1"]
    fn adopt_takes_over_a_gear_lever_install() {
        use crate::backend::appimage::tests::{write_fixture_appimage, TestEnv, DESKTOP_WITH_ICON};
        let _env = TestEnv::new("adopt");
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let applications = home.join(".local/share/applications");
        std::fs::create_dir_all(&applications).unwrap();
        let app = home.join("AppImages/fixture.appimage");
        write_fixture_appimage(&app, DESKTOP_WITH_ICON);
        std::fs::create_dir_all(home.join("AppImages/.icons")).unwrap();
        let icon = home.join("AppImages/.icons/fixture");
        std::fs::write(&icon, "png").unwrap();
        let launcher = applications.join("fixture.desktop");
        std::fs::write(
            &launcher,
            format!(
                "[Desktop Entry]\nName=Fixture\nIcon={}\nExec=env DESKTOPINTEGRATION=1 {} %F\n",
                icon.display(),
                app.display()
            ),
        )
        .unwrap();
        let handler = applications.join("fixture-handler.desktop");
        std::fs::write(
            &handler,
            format!(
                "[Desktop Entry]\nName=Fixture\nNoDisplay=true\nExec=\"{}\" %u\n",
                app.display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let link = home.join(".local/bin/fixture");
        std::os::unix::fs::symlink(&app, &link).unwrap();

        let found = scan_user().unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let adopted = adopt(&found[0], true).unwrap();
        assert!(adopted.warnings.is_empty(), "{:?}", adopted.warnings);
        let new = adopted.app.appimage_path.clone();
        assert!(new.starts_with(home.join("Applications")));
        assert!(!app.exists(), "the AppImage was moved");
        assert!(
            !launcher.exists() && !icon.exists(),
            "old launcher and icon trashed"
        );
        assert_eq!(std::fs::read_link(&link).unwrap(), new);
        let handler_text = std::fs::read_to_string(&handler).unwrap();
        assert!(handler_text.contains(&new.display().to_string()));
        assert!(scan_user().unwrap().is_empty(), "nothing is left unmanaged");
        assert_eq!(list_integrated().len(), 1);
    }

    #[test]
    fn a_hidden_handler_is_pointed_at_the_new_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("handler");
        let old = root.join("old.AppImage");
        let new = root.join("Applications/new.AppImage");
        appimage(&old);
        appimage(&new);
        let handler = root.join("app-handler.desktop");
        std::fs::write(
            &handler,
            format!(
                "[Desktop Entry]\nName=App\nNoDisplay=true\n\
                 MimeType=x-scheme-handler/app\nExec=\"{}\" %u\n",
                old.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&handler, std::fs::Permissions::from_mode(0o750)).unwrap();
        let old_real = old.canonicalize().unwrap();
        let program = handler_program(&handler, &old_real).unwrap();
        repoint_handler(&handler, &program, &new).unwrap();
        let mode = std::fs::metadata(&handler).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750, "the handler keeps its permissions");
        let text = std::fs::read_to_string(&handler).unwrap();
        assert!(text.contains(&format!("Exec=\"{}\" %u", new.display())));
        assert!(text.contains("MimeType=x-scheme-handler/app"));
        // It no longer starts the old file: left alone.
        assert!(handler_program(&handler, &old_real).is_err());
        assert!(repoint_handler(&handler, &program, &new).is_err());

        // Started through a link the scan does not see: the link is read
        // before the move, and the handler still follows the file.
        let alias = root.join("bin/app");
        std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&old, &alias).unwrap();
        std::fs::write(
            &handler,
            format!(
                "[Desktop Entry]\nNoDisplay=true\nExec=\"{}\" %u\n",
                alias.display()
            ),
        )
        .unwrap();
        let program = handler_program(&handler, &old_real).unwrap();
        std::fs::rename(&old, root.join("moved.AppImage")).unwrap();
        repoint_handler(&handler, &program, &new).unwrap();
        let text = std::fs::read_to_string(&handler).unwrap();
        assert!(text.contains(&format!("Exec=\"{}\" %u", new.display())));

        // Only the program changes: arguments and assignments that contain
        // the same text keep it.
        std::fs::rename(root.join("moved.AppImage"), &old).unwrap();
        let alias = alias.display();
        std::fs::write(
            &handler,
            format!(
                "[Desktop Entry]\nNoDisplay=true\nTryExec={alias}\n\
                 Exec=env APP_HOME={alias}-data \"{alias}\" --user-data-dir={alias}-profile {alias} %u\n"
            ),
        )
        .unwrap();
        let program = handler_program(&handler, &old_real).unwrap();
        std::fs::rename(&old, root.join("moved.AppImage")).unwrap();
        repoint_handler(&handler, &program, &new).unwrap();
        let text = std::fs::read_to_string(&handler).unwrap();
        let new = new.display();
        assert!(text.contains(&format!("TryExec={new}\n")), "{text}");
        assert!(
            text.contains(&format!(
                "Exec=env APP_HOME={alias}-data \"{new}\" --user-data-dir={alias}-profile {alias} %u\n"
            )),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_whole_program_argument_is_replaced() {
        assert_eq!(
            replace_program(r#" "/a/app" --dir="/a/app" %u"#, "/a/app", "/b/new").as_deref(),
            Some(r#" "/b/new" --dir="/a/app" %u"#)
        );
        assert_eq!(
            replace_program("/a/app-x /a/app", "/a/app", "/b/new").as_deref(),
            Some("/a/app-x /b/new")
        );
        assert_eq!(replace_program("/a/apps %u", "/a/app", "/b/new"), None);
    }

    #[test]
    fn a_folder_that_cannot_be_read_fails_the_scan() {
        let root = temp_dir("unreadable");
        let places = |applications: PathBuf| Places {
            destination: root.join("Applications"),
            applications,
            folders: vec![root.join("missing")],
            mimeapps: Vec::new(),
            icon_themes: Vec::new(),
        };
        // Missing folders are empty.
        assert_eq!(scan(&places(root.join("nothing")), &[]), Ok(Vec::new()));
        // One that exists but cannot be listed (here a file, so this
        // holds as root too) is an error, not an empty list.
        let not_a_dir = root.join("applications");
        std::fs::write(&not_a_dir, "").unwrap();
        let err = scan(&places(not_a_dir), &[]).unwrap_err();
        assert!(err.contains("could not read"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_is_repointed_only_while_it_still_points_at_the_old_file() {
        let root = temp_dir("repoint");
        let old = root.join("old.AppImage");
        let new = root.join("new.AppImage");
        appimage(&old);
        appimage(&new);
        let link = root.join("app");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        repoint_link(&link, &old, &new).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), new);
        // Now it points elsewhere: left alone.
        assert!(repoint_link(&link, &old, &root.join("third")).is_err());
        assert_eq!(std::fs::read_link(&link).unwrap(), new);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod live {
    /// Prints what the scan finds in this account (reads only).
    #[test]
    #[ignore = "reads the real home directory; run with --ignored --nocapture"]
    fn print_user_scan() {
        // Test builds count `#!` scripts as AppImages; leave them out here.
        let real = |app: &super::ForeignAppImage| {
            std::fs::read(&app.path).is_ok_and(|b| b.starts_with(b"\x7fELF"))
        };
        for app in super::scan_user().unwrap().into_iter().filter(real) {
            println!("{} — {}", app.name, app.path.display());
            for line in app.plan() {
                println!("    {line}");
            }
        }
    }
}
