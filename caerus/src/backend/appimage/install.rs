// SPDX-License-Identifier: GPL-3.0-or-later
//! Putting an AppImage, its icon and its launcher in place, all or nothing.
use super::extract::Extracted;
use super::{
    applications_dir, data_home, extension_of, home_applications_dir, icons_dir, trash_or_delete,
    valid_extension, AppImageApp, FileIdentity, InstallIdentity,
};
use crate::backend::appimage_desktop::{stored_value, write_desktop_entry, DesktopEntryFields};
use crate::backend::appimage_launch::{self, LaunchOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Held while Caerus allocates ids and commits files, so two writers (two
/// windows, or an add, update or removal racing) cannot pick the same id or interleave
/// their renames. Released when dropped.
pub(super) fn writer_lock() -> Result<std::fs::File, String> {
    let dir = applications_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".caerus-appimage.lock"))
        .map_err(|e| format!("could not open the install lock: {e}"))?;
    file.lock()
        .map_err(|e| format!("could not take the install lock: {e}"))?;
    Ok(file)
}

/// A name fragment unique to this operation, so staging and backup files of
/// concurrent or interrupted operations never collide.
pub(super) fn operation_tag() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Creates `path` (which must not exist; `O_EXCL` also refuses a symlink
/// planted there), writes `contents`, applies `permissions` if given and
/// syncs it to disk. The file is removed again if any step fails.
pub(super) fn write_new_file(
    path: &Path,
    contents: &str,
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let written = file
        .write_all(contents.as_bytes())
        .and_then(|()| match permissions {
            Some(permissions) => file.set_permissions(permissions),
            None => Ok(()),
        })
        .and_then(|()| file.sync_all());
    if written.is_err() {
        // A left-over file only takes space.
        let _ = std::fs::remove_file(path);
    }
    written
}

pub(super) fn sanitize_id(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    let mut id = String::with_capacity(lower.len());
    let mut last_was_dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            id.push(ch);
            last_was_dash = false;
        } else if !last_was_dash {
            id.push('-');
            last_was_dash = true;
        }
    }
    id.trim_matches('-').to_string()
}

/// Picks an id for `file_name`, disambiguating with a numeric suffix
/// against every id already in use — both the destination AppImage file
/// name and the desktop file name are derived from this id, so a unique id
/// guarantees integrating a second, differently-sourced AppImage never
/// overwrites a first one that happens to share a file name. Checks both
/// names an id produces: a leftover `<id>.<extension>` with no matching
/// `.desktop` entry (from an interrupted previous integration, say) must
/// still block reuse of that id, or it would be silently overwritten.
pub(super) fn allocate_id(file_name: &str, extension: &str) -> String {
    let mut base = sanitize_id(file_name);
    if base.is_empty() {
        // A name with no ASCII letters or digits at all.
        base = "appimage".to_string();
    }
    let mut candidate = base.clone();
    let mut n = 2;
    while applications_dir()
        .join(format!("{candidate}.desktop"))
        .exists()
        || home_applications_dir()
            .join(format!("{candidate}.{extension}"))
            .exists()
    {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

/// Moves `from` to `to`, copying across filesystems. On failure nothing is
/// left at `to`: a copy whose source can't then be removed (a read-only
/// folder) is deleted again rather than left behind as a stray duplicate.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let result = std::fs::copy(from, to).and_then(|_| std::fs::remove_file(from));
    if result.is_err() {
        // A left-over file only takes space.
        let _ = std::fs::remove_file(to);
    }
    result
}

/// `path`'s extension when it is a plain one (ASCII letters and digits,
/// at most 16), otherwise `AppImage`: it becomes part of the installed
/// file name and so of the launcher's `Exec=` line.
pub(super) fn safe_extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .filter(|e| valid_extension(e))
        .unwrap_or("AppImage")
        .to_string()
}

/// Where and how `install` puts an extracted AppImage.
pub(super) struct InstallTarget<'a> {
    /// Names the desktop entry, the icon and the AppImage file.
    pub(super) id: &'a str,
    pub(super) update_source: &'a str,
    pub(super) version: &'a str,
    pub(super) revision: &'a str,
    pub(super) launch: &'a LaunchOptions,
    /// Copy `source_path` instead of moving it, leaving it where it is.
    pub(super) keep_source: bool,
    /// The integration this install replaces in place (an update), if any.
    pub(super) replacing: Option<&'a AppImageApp>,
}

/// Installs `source_path` under `target.id`. Every file is staged under a
/// temporary name first and renamed into place last, so a failure before
/// that leaves the previous state (no app, or the old version) intact and
/// moves `source_path` back where it was. When replacing, the new file
/// takes the installed one's exact path (whatever the release asset's
/// suffix), and renaming over the old files keeps the desktop-file ID, so
/// pinned launchers and MIME associations survive the update. The old
/// AppImage and icon stay hard-linked aside until the desktop entry
/// commits, and are put back if it can't be.
pub(super) fn install(
    source_path: &Path,
    extracted: &Extracted,
    target: &InstallTarget,
) -> Result<AppImageApp, String> {
    let id = target.id;
    // What is returned must equal what the launcher says when it is read
    // back, or the next change is refused as made by someone else.
    let name = stored_value(extracted.entry.name.as_deref().unwrap_or(id));
    let update_source = stored_value(target.update_source);
    let version = stored_value(target.version);
    let revision = stored_value(target.revision);
    if !home_applications_dir().is_absolute() || !data_home().is_absolute() {
        return Err(
            "HOME or XDG_DATA_HOME is not an absolute path; refusing to \
                    install into a relative location"
                .to_string(),
        );
    }
    let appimage_dest = match target.replacing {
        Some(old) => old.appimage_path.clone(),
        None => home_applications_dir().join(format!("{id}.{}", safe_extension(source_path))),
    };
    let dest_dir = appimage_dest
        .parent()
        .map_or_else(home_applications_dir, Path::to_path_buf);
    let dest_name = appimage_dest
        .file_name()
        .map_or_else(|| id.to_string(), |n| n.to_string_lossy().into_owned());
    let tag = operation_tag();
    let appimage_staged = dest_dir.join(format!(".{dest_name}.caerus-new-{tag}"));
    let appimage_backup = dest_dir.join(format!(".{dest_name}.caerus-old-{tag}"));
    let desktop_dest = applications_dir().join(format!("{id}.desktop"));
    let desktop_staged = applications_dir().join(format!("{id}.desktop.{tag}.tmp"));
    let icon_dest = extracted
        .icon
        .as_ref()
        .map(|(_, ext)| icons_dir().join(format!("{id}.{ext}")));
    let icon_staged = icon_dest
        .as_ref()
        .map(|dest| dest.with_extension(format!("{}.{tag}.tmp", extension_of(dest))));
    let icon_backup = icon_dest
        .as_ref()
        .map(|dest| dest.with_extension(format!("{}.caerus-old-{tag}", extension_of(dest))));

    // Returns a description if the moved source could not be put back, so the
    // caller can tell the user where the file is.
    let discard_staged = |appimage_moved: bool| -> Option<String> {
        // A left-over file only takes space.
        let _ = std::fs::remove_file(&desktop_staged);
        if let Some(staged) = &icon_staged {
            // A left-over file only takes space.
            let _ = std::fs::remove_file(staged);
        }
        if appimage_moved {
            if target.keep_source {
                // A left-over file only takes space.
                let _ = std::fs::remove_file(&appimage_staged);
            } else if let Err(e) = move_file(&appimage_staged, source_path) {
                return Some(format!(
                    "; could not move it back to {} ({e}); it is at {}",
                    source_path.display(),
                    appimage_staged.display()
                ));
            }
        }
        None
    };

    // Stage everything. The icon first: the entry only names an icon that
    // was actually staged.
    let mut icon_path = match (&extracted.icon, &icon_staged) {
        (Some((icon_src, _)), Some(staged)) => std::fs::create_dir_all(icons_dir())
            .and_then(|()| std::fs::copy(icon_src, staged))
            .is_ok()
            .then(|| icon_dest.clone())
            .flatten(),
        _ => None,
    };
    let appimage_path_str = appimage_dest.to_string_lossy().into_owned();
    if appimage_path_str.chars().any(char::is_control) {
        discard_staged(false);
        return Err(format!(
            "cannot install to {}: the path contains control characters",
            appimage_dest.display()
        ));
    }
    let exec =
        match appimage_launch::compose_exec(&appimage_path_str, target.launch, &["%U".to_string()])
        {
            Ok(exec) => exec,
            Err(e) => {
                discard_staged(false);
                return Err(format!("invalid launch options: {e}"));
            }
        };
    let render = |icon: Option<&str>| {
        write_desktop_entry(&DesktopEntryFields {
            name: &name,
            comment: extracted.entry.comment.as_deref(),
            icon,
            categories: extracted.entry.categories.as_deref(),
            exec: &exec,
            appimage_path: &appimage_path_str,
            update_source: &update_source,
            version: &version,
            revision: &revision,
            launch: target.launch,
        })
    };

    if let Err(e) = std::fs::create_dir_all(applications_dir()).and_then(|()| {
        write_new_file(
            &desktop_staged,
            &render(icon_path.as_ref().map(|_| id)),
            None,
        )
    }) {
        discard_staged(false);
        return Err(format!("could not write the desktop entry: {e}"));
    }
    if let Err(e) = std::fs::create_dir_all(&dest_dir) {
        discard_staged(false);
        return Err(format!("could not create {}: {e}", dest_dir.display()));
    }
    let staged = if target.keep_source {
        std::fs::copy(source_path, &appimage_staged).map(|_| ())
    } else {
        move_file(source_path, &appimage_staged)
    };
    let moved = staged.is_ok();
    // The user's file may be a 0644 download; the installed one must run.
    let staged = staged.and_then(|()| {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&appimage_staged)?.permissions().mode();
        std::fs::set_permissions(
            &appimage_staged,
            std::fs::Permissions::from_mode(mode | 0o755),
        )
    });
    if let Err(e) = staged {
        // Whatever reached the staging path must go back (a moved source)
        // or be removed (a copy), never just deleted.
        let restore = if moved {
            discard_staged(true).unwrap_or_default()
        } else {
            // A left-over file only takes space.
            let _ = std::fs::remove_file(&appimage_staged);
            discard_staged(false);
            String::new()
        };
        return Err(format!(
            "could not {} the AppImage into {}: {e}{restore}",
            if target.keep_source { "copy" } else { "move" },
            dest_dir.display()
        ));
    }

    // Keep the files about to be overwritten recoverable until the entry
    // that lists them commits.
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let backup_targets = [
        Some((&appimage_dest, &appimage_backup)),
        icon_dest.as_ref().zip(icon_backup.as_ref()),
    ];
    for (dest, backup) in backup_targets.into_iter().flatten() {
        if target.replacing.is_none() || !dest.is_file() {
            continue;
        }
        // A left-over backup only takes space.
        let _ = std::fs::remove_file(backup);
        if let Err(e) =
            std::fs::hard_link(dest, backup).or_else(|_| std::fs::copy(dest, backup).map(|_| ()))
        {
            let restore = discard_staged(true).unwrap_or_default();
            for (_, backup) in &backups {
                // A left-over backup only takes space.
                let _ = std::fs::remove_file(backup);
            }
            return Err(format!(
                "could not keep a copy of {} to restore if the update fails: {e}{restore}",
                dest.display()
            ));
        }
        backups.push((dest.clone(), backup.clone()));
    }
    let drop_backups = |backups: &[(PathBuf, PathBuf)]| {
        for (_, backup) in backups {
            // A left-over backup only takes space.
            let _ = std::fs::remove_file(backup);
        }
    };

    // Commit: the AppImage, then its icon, then the entry that lists it.
    if let Err(e) = std::fs::rename(&appimage_staged, &appimage_dest) {
        let restore = discard_staged(true).unwrap_or_default();
        drop_backups(&backups);
        return Err(format!("could not install the AppImage: {e}{restore}"));
    }
    if let (Some(staged), Some(dest)) = (&icon_staged, &icon_path) {
        if std::fs::rename(staged, dest).is_err() {
            // The entry must not name an icon that isn't there.
            let _ = std::fs::remove_file(staged);
            icon_path = None;
        }
    }
    let committed = if icon_path.is_none() && icon_staged.is_some() {
        std::fs::remove_file(&desktop_staged)
            .and_then(|()| write_new_file(&desktop_staged, &render(None), None))
            .and_then(|()| std::fs::rename(&desktop_staged, &desktop_dest))
    } else {
        std::fs::rename(&desktop_staged, &desktop_dest)
    };
    if let Err(e) = committed {
        discard_staged(false);
        let mut failures = Vec::new();
        // The new icon goes unless a backup is about to replace it.
        if let Some(icon) = &icon_path {
            if !backups.iter().any(|(dest, _)| dest == icon) {
                // A left-over file only takes space.
                let _ = std::fs::remove_file(icon);
            }
        }
        // A binary with no backup (a fresh install, or an update whose old
        // file had gone missing) was published by this operation: unpublish it.
        let appimage_backed_up = backups.iter().any(|(dest, _)| dest == &appimage_dest);
        if !appimage_backed_up && target.keep_source {
            // The error that led here is the one to report.
            let _ = std::fs::remove_file(&appimage_dest);
        } else if !appimage_backed_up {
            if let Err(e) = move_file(&appimage_dest, source_path) {
                failures.push(format!(
                    "could not move {} back: {e}",
                    appimage_dest.display()
                ));
            }
        }
        for (dest, backup) in &backups {
            if let Err(e) = std::fs::rename(backup, dest) {
                failures.push(format!(
                    "could not restore {} from {}: {e}",
                    dest.display(),
                    backup.display()
                ));
            }
        }
        let mut message = format!("could not finalize the desktop entry: {e}");
        if !failures.is_empty() {
            message.push_str("; rollback also failed: ");
            message.push_str(&failures.join("; "));
        }
        return Err(message);
    }
    drop_backups(&backups);

    // An update whose icon type changed leaves the old icon under another
    // name; nothing lists it any more.
    if let Some(old_icon) = target.replacing.and_then(|old| old.icon_path.as_ref()) {
        if icon_path.as_ref() != Some(old_icon) {
            // A left-over icon is harmless.
            let _ = trash_or_delete(old_icon);
        }
    }

    Ok(AppImageApp {
        identity: InstallIdentity {
            desktop: FileIdentity::at(&desktop_dest),
            binary: FileIdentity::at(&appimage_dest),
        },
        desktop_path: desktop_dest,
        appimage_path: appimage_dest,
        name,
        icon_path,
        update_source,
        version,
        revision,
        launch: target.launch.clone(),
    })
}
