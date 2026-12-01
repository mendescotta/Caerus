//! Integrates, lists, and removes locally managed AppImages: extracts each
//! one's embedded desktop entry and icon, moves it into `~/Applications`,
//! and writes a `.desktop` file carrying Caerus's own vendor keys so later
//! listing needs no separate state file.

use crate::backend::appimage_desktop::{
    parse_desktop_entry, write_desktop_entry, DesktopEntryFields,
};
use crate::backend::appimage_elf::read_upd_info_from_path;
use crate::backend::appimage_update_source::{embedded_info_to_source, format_update_source};
use gio::prelude::*;
use glib::subclass::prelude::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppImageApp {
    pub desktop_path: PathBuf,
    pub appimage_path: PathBuf,
    pub name: String,
    pub icon_path: Option<PathBuf>,
    pub update_source: String,
    pub version: String,
}

/// Unlike `flatpak_available()`, this is not a runtime probe — the feature
/// has no external binary to check for — but the nav entry still needs to
/// know, at compile time, whether this module or its stub is active.
pub fn appimage_available() -> bool {
    true
}

fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn applications_dir() -> PathBuf {
    data_home().join("applications")
}

fn icons_dir() -> PathBuf {
    data_home().join("icons/hicolor/scalable/apps")
}

fn home_applications_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from("Applications"),
        |h| PathBuf::from(h).join("Applications"),
    )
}

/// Where scratch directories go: `$XDG_CACHE_HOME/caerus` (or
/// `~/.cache/caerus`), falling back to the shared temp dir. Not
/// `$XDG_RUNTIME_DIR`: that is usually a small tmpfs (about 10% of RAM),
/// which a large AppImage's extraction or a downloaded update could fill.
fn scratch_base_from(
    cache_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    cache_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join(".cache")))
        .map_or_else(std::env::temp_dir, |cache| cache.join("caerus"))
}

fn scratch_base_dir() -> PathBuf {
    scratch_base_from(
        std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()),
        std::env::var_os("HOME"),
    )
}

/// Creates a fresh, exclusively-owned scratch directory, mode 0700, under
/// `scratch_base_dir()` (created 0700 first if missing).
/// Uses `create_dir` (never `create_dir_all`) so a pre-existing path —
/// planted by another local user as a symlink or directory in a shared
/// `/tmp` — is never silently reused; a name collision retries with a
/// fresh one instead.
pub(crate) fn unique_scratch_dir(prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = scratch_base_dir();
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    if base != std::env::temp_dir() {
        builder.recursive(true).create(&base)?;
        builder.recursive(false);
    }
    for _ in 0..16 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let candidate = base.join(format!("{prefix}-{}-{n}-{nanos:x}", std::process::id()));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "could not allocate a unique scratch directory",
    ))
}

/// Removes its directory on drop, so every early return out of `integrate`
/// (a failed extraction, a missing desktop entry, a failed move) still
/// cleans up the scratch directory instead of leaking it.
pub(crate) struct ScratchGuard(pub(crate) PathBuf);

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sanitize_id(file_name: &str) -> String {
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

fn vendor_key(contents: &str, key: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_string())
    })
}

/// Picks an id for `file_name`, disambiguating with a numeric suffix
/// against every id already in use — both the destination AppImage file
/// name and the desktop file name are derived from this id, so a unique id
/// guarantees integrating a second, differently-sourced AppImage never
/// overwrites a first one that happens to share a file name. Checks both
/// names an id produces: a leftover `<id>.<extension>` with no matching
/// `.desktop` entry (from an interrupted previous integration, say) must
/// still block reuse of that id, or it would be silently overwritten.
fn allocate_id(file_name: &str, extension: &str) -> String {
    let base = sanitize_id(file_name);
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

/// Finds the icon file `icon_value` names at the image root, accepting
/// only a regular file that really lives inside `squashfs_root` (a symlink
/// pointing back out at the host is ignored).
fn resolve_icon(squashfs_root: &Path, icon_value: &str) -> Option<(PathBuf, String)> {
    let root = squashfs_root.canonicalize().ok()?;
    let inside = |path: &Path| {
        path.canonicalize()
            .is_ok_and(|real| real.starts_with(&root) && real.is_file())
    };
    let direct = squashfs_root.join(icon_value);
    if inside(&direct) {
        let ext = direct
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_string();
        return Some((direct, ext));
    }
    for ext in ["png", "svg"] {
        let candidate = squashfs_root.join(format!("{icon_value}.{ext}"));
        if inside(&candidate) {
            return Some((candidate, ext.to_string()));
        }
    }
    None
}

fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

/// Runs the AppImage's own `--appimage-extract <pattern>` in `dir`,
/// unpacking only the matching paths into `dir/squashfs-root`. On failure
/// the error carries the exit status and the runtime's last stderr line
/// (a full disk, say), not a guess.
fn extract_matching(source: &Path, dir: &Path, pattern: &str) -> Result<(), String> {
    let output = Command::new(source)
        .arg("--appimage-extract")
        .arg(pattern)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("could not run {}: {e}", source.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it may not be an AppImage");
    Err(format!(
        "could not extract {} ({}): {reason}",
        source.display(),
        output.status
    ))
}

/// The `--appimage-extract` pattern for an icon name, or `None` if the
/// name can't be matched safely (absolute, escaping the image, or holding
/// glob characters). A bare theme name matches any extension.
fn icon_pattern(icon: &str) -> Option<String> {
    let path = Path::new(icon);
    if icon.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || icon.contains(['*', '?', '[', ']', '\\'])
    {
        return None;
    }
    let has_image_ext = matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("png" | "svg" | "xpm")
    );
    Some(if has_image_ext {
        icon.to_string()
    } else {
        format!("{icon}.*")
    })
}

/// Joins a symlink's relative `target` onto the directory holding it, both
/// relative to the image root, refusing anything that leaves the image.
fn image_relative(link_dir: &Path, target: &Path) -> Option<PathBuf> {
    if target.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in link_dir.join(target).components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Extracts the icon `icon` names. Root-level icons are often symlinks
/// into `usr/share/icons`, which a pattern extraction leaves dangling, so
/// each link's target is extracted in turn (a few hops at most).
fn extract_icon(source: &Path, dir: &Path, icon: &str) -> Option<(PathBuf, String)> {
    let root = dir.join("squashfs-root");
    extract_matching(source, dir, &icon_pattern(icon)?).ok()?;
    let candidates = [
        PathBuf::from(icon),
        PathBuf::from(format!("{icon}.png")),
        PathBuf::from(format!("{icon}.svg")),
    ];
    for mut relative in candidates {
        for _ in 0..4 {
            let Ok(target) = std::fs::read_link(root.join(&relative)) else {
                break;
            };
            let link_dir = relative.parent().unwrap_or(Path::new("")).to_path_buf();
            let Some(next) = image_relative(&link_dir, &target) else {
                break;
            };
            let Some(pattern) = next.to_str().filter(|p| icon_pattern(p).is_some()) else {
                break;
            };
            if extract_matching(source, dir, pattern).is_err() {
                break;
            }
            relative = next;
        }
    }
    resolve_icon(&root, icon)
}

/// An AppImage whose desktop entry and icon were extracted and checked,
/// before anything is installed. Holds the scratch directory open.
struct Extracted {
    entry: crate::backend::appimage_desktop::DesktopEntry,
    icon: Option<(PathBuf, String)>,
    _scratch: ScratchGuard,
}

/// Extracts only `source_path`'s root desktop entry and its icon (never
/// the whole image). Fails, touching nothing, if the file can't be
/// extracted or carries no desktop entry.
fn extract(source_path: &Path) -> Result<Extracted, String> {
    // Browser-downloaded AppImages are typically saved mode 0644; make sure
    // the file is executable before relying on it to run its own
    // `--appimage-extract` self-extraction.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(source_path) {
            let mut perms = meta.permissions();
            if perms.mode() & 0o100 == 0 {
                perms.set_mode(perms.mode() | 0o100);
                let _ = std::fs::set_permissions(source_path, perms);
            }
        }
    }

    let tmp_dir = unique_scratch_dir("caerus-appimage-extract")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let scratch = ScratchGuard(tmp_dir.clone());
    extract_matching(source_path, &tmp_dir, "*.desktop")?;

    let squashfs_root = tmp_dir.join("squashfs-root");
    let desktop_file = std::fs::read_dir(&squashfs_root)
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .find(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("desktop"))
        })
        .map(|e| e.path());
    let Some(desktop_file) = desktop_file else {
        return Err(format!(
            "no desktop entry found inside {}",
            source_path.display()
        ));
    };
    let Ok(desktop_contents) = std::fs::read_to_string(&desktop_file) else {
        return Err(format!(
            "could not read the desktop entry inside {}",
            source_path.display()
        ));
    };
    let entry = parse_desktop_entry(&desktop_contents);
    let icon = entry
        .icon
        .as_deref()
        .and_then(|icon| extract_icon(source_path, &tmp_dir, icon));
    Ok(Extracted {
        entry,
        icon,
        _scratch: scratch,
    })
}

/// Where and how `install` puts an extracted AppImage.
struct InstallTarget<'a> {
    /// Names the desktop entry, the icon and the AppImage file.
    id: &'a str,
    update_source: &'a str,
    version: &'a str,
    /// The integration this install replaces in place (an update), if any.
    replacing: Option<&'a AppImageApp>,
}

/// Installs `source_path` under `target.id`. Every file is staged under a
/// temporary name first and renamed into place last, so a failure before
/// that leaves the previous state (no app, or the old version) intact and
/// moves `source_path` back where it was. When replacing, renaming over
/// the old files keeps the desktop-file ID, so pinned launchers and MIME
/// associations survive the update.
fn install(
    source_path: &Path,
    extracted: &Extracted,
    target: &InstallTarget,
) -> Result<AppImageApp, String> {
    let id = target.id;
    let extension = source_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("AppImage")
        .to_string();
    let name = extracted
        .entry
        .name
        .clone()
        .unwrap_or_else(|| id.to_string());
    let appimage_dest = home_applications_dir().join(format!("{id}.{extension}"));
    let appimage_staged = home_applications_dir().join(format!(".{id}.{extension}.caerus-new"));
    let desktop_dest = applications_dir().join(format!("{id}.desktop"));
    let desktop_staged = applications_dir().join(format!("{id}.desktop.tmp"));
    let icon_dest = extracted
        .icon
        .as_ref()
        .map(|(_, ext)| icons_dir().join(format!("{id}.{ext}")));
    let icon_staged = icon_dest
        .as_ref()
        .map(|dest| dest.with_extension(format!("{}.tmp", extension_of(dest))));

    let discard_staged = |appimage_moved: bool| {
        let _ = std::fs::remove_file(&desktop_staged);
        if let Some(staged) = &icon_staged {
            let _ = std::fs::remove_file(staged);
        }
        if appimage_moved {
            let _ = move_file(&appimage_staged, source_path);
        }
    };

    // Stage everything. The icon first: the entry only names an icon that
    // was actually staged.
    let icon_path = match (&extracted.icon, &icon_staged) {
        (Some((icon_src, _)), Some(staged)) => std::fs::create_dir_all(icons_dir())
            .and_then(|()| std::fs::copy(icon_src, staged))
            .is_ok()
            .then(|| icon_dest.clone())
            .flatten(),
        _ => None,
    };
    let exec = format!("\"{}\" %U", appimage_dest.display());
    let appimage_path_str = appimage_dest.to_string_lossy().into_owned();
    let desktop_contents = write_desktop_entry(&DesktopEntryFields {
        name: &name,
        comment: extracted.entry.comment.as_deref(),
        icon: icon_path.as_ref().map(|_| id),
        categories: extracted.entry.categories.as_deref(),
        exec: &exec,
        appimage_path: &appimage_path_str,
        update_source: target.update_source,
        version: target.version,
    });

    if let Err(e) = std::fs::create_dir_all(applications_dir())
        .and_then(|()| std::fs::write(&desktop_staged, &desktop_contents))
    {
        discard_staged(false);
        return Err(format!("could not write the desktop entry: {e}"));
    }
    if let Err(e) = std::fs::create_dir_all(home_applications_dir()) {
        discard_staged(false);
        return Err(format!("could not create ~/Applications: {e}"));
    }
    if let Err(e) = move_file(source_path, &appimage_staged) {
        discard_staged(false);
        return Err(format!(
            "could not move the AppImage into ~/Applications: {e}"
        ));
    }

    // Commit: the AppImage, then its icon, then the entry that lists it.
    if let Err(e) = std::fs::rename(&appimage_staged, &appimage_dest) {
        discard_staged(true);
        return Err(format!("could not install the AppImage: {e}"));
    }
    if let (Some(staged), Some(dest)) = (&icon_staged, &icon_path) {
        let _ = std::fs::rename(staged, dest);
    }
    if let Err(e) = std::fs::rename(&desktop_staged, &desktop_dest) {
        discard_staged(false);
        if target.replacing.is_none() {
            let _ = move_file(&appimage_dest, source_path);
            if let Some(icon) = &icon_path {
                let _ = std::fs::remove_file(icon);
            }
            return Err(format!("could not finalize the desktop entry: {e}"));
        }
        return Err(format!(
            "installed the new AppImage, but could not update its desktop entry: {e}"
        ));
    }

    // An update whose file name or icon type changed leaves the old copies
    // under other names; nothing lists them any more.
    if let Some(old) = target.replacing {
        if old.appimage_path != appimage_dest {
            let _ = trash_or_delete(&old.appimage_path);
        }
        if let Some(old_icon) = &old.icon_path {
            if icon_path.as_ref() != Some(old_icon) {
                let _ = trash_or_delete(old_icon);
            }
        }
    }

    Ok(AppImageApp {
        desktop_path: desktop_dest,
        appimage_path: appimage_dest,
        name,
        icon_path,
        update_source: target.update_source.to_string(),
        version: target.version.to_string(),
    })
}

fn extension_of(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

/// Extracts `source_path`'s embedded desktop entry and icon, moves it into
/// `~/Applications` under a fresh id, and writes the generated `.desktop`
/// file. Fails cleanly (nothing moved, nothing written) if extraction
/// itself fails.
pub fn integrate(source_path: &Path) -> Result<AppImageApp, String> {
    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "AppImage path has no file name".to_string())?
        .to_string();
    let extracted = extract(source_path)?;
    let extension = Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("AppImage")
        .to_string();
    let id = allocate_id(&file_name, &extension);
    let update_source = read_upd_info_from_path(source_path)
        .map(|raw| format_update_source(&embedded_info_to_source(&raw)))
        .unwrap_or_default();
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id: &id,
            update_source: &update_source,
            version: "",
            replacing: None,
        },
    )
}

/// Replaces `app` in place with the AppImage at `source_path`, keeping its
/// id, configured update source and install location, and recording
/// `version`. The new file is extracted and checked first; if that fails,
/// the installed app is untouched.
pub(crate) fn replace(
    app: &AppImageApp,
    source_path: &Path,
    version: &str,
) -> Result<AppImageApp, String> {
    let id = app
        .desktop_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "the installed app has no desktop file name".to_string())?;
    let extracted = extract(source_path)?;
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id,
            update_source: &app.update_source,
            version,
            replacing: Some(app),
        },
    )
}

fn find_icon_path(id: &str) -> Option<PathBuf> {
    ["png", "svg"]
        .into_iter()
        .map(|ext| icons_dir().join(format!("{id}.{ext}")))
        .find(|p| p.is_file())
}

fn app_from_desktop_file(path: &Path, contents: &str) -> Option<AppImageApp> {
    let appimage_path = vendor_key(contents, "X-Caerus-AppImagePath")?;
    let parsed = parse_desktop_entry(contents);
    let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    Some(AppImageApp {
        desktop_path: path.to_path_buf(),
        appimage_path: PathBuf::from(appimage_path),
        name: parsed.name.unwrap_or_else(|| id.to_string()),
        icon_path: parsed.icon.and(find_icon_path(id)),
        update_source: vendor_key(contents, "X-Caerus-UpdateSource").unwrap_or_default(),
        version: vendor_key(contents, "X-Caerus-Version").unwrap_or_default(),
    })
}

/// Scans `$XDG_DATA_HOME/applications/*.desktop` for files Caerus wrote
/// (carrying `X-Caerus-AppImagePath`) whose target AppImage still exists.
/// A desktop file whose target is gone is silently skipped.
pub fn list_integrated() -> Vec<AppImageApp> {
    let Ok(entries) = std::fs::read_dir(applications_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("desktop"))
        .filter_map(|e| {
            let path = e.path();
            let contents = std::fs::read_to_string(&path).ok()?;
            app_from_desktop_file(&path, &contents)
        })
        .filter(|app| app.appimage_path.exists())
        .collect()
}

fn trash_or_delete(path: &Path) -> Result<(), String> {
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
/// itself, then its desktop entry, then the icon Caerus wrote (if any).
/// There is deliberately no permanent-delete fallback (see
/// `trash_or_delete`); a failure leaves the remaining files in place.
pub fn remove(app: &AppImageApp) -> Result<(), String> {
    remove_with(app, trash_or_delete)
}

/// The AppImage goes first: `list_integrated` finds apps only through
/// their desktop entry, so if the AppImage can't be trashed, the entry must
/// still be there for the row to stay visible and the removal retryable.
fn remove_with(
    app: &AppImageApp,
    trash: impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    trash(&app.appimage_path)?;
    trash(&app.desktop_path)?;
    if let Some(icon) = &app.icon_path {
        let _ = trash(icon);
    }
    Ok(())
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AppImageAppObject {
        pub app: RefCell<AppImageApp>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppImageAppObject {
        const NAME: &'static str = "CaerusAppImageAppObject";
        type Type = super::AppImageAppObject;
    }
    impl ObjectImpl for AppImageAppObject {}
}

glib::wrapper! {
    pub struct AppImageAppObject(ObjectSubclass<imp::AppImageAppObject>);
}

impl AppImageAppObject {
    pub fn new(app: AppImageApp) -> Self {
        let object: Self = glib::Object::new();
        object.imp().app.replace(app);
        object
    }

    pub fn app(&self) -> AppImageApp {
        self.imp().app.borrow().clone()
    }
}

/// A synchronous view over `list_integrated()` — reloading is a directory
/// scan, not a subprocess call, so no background worker thread is needed
/// (unlike `FlatpakStore`, which queries a CLI tool).
#[derive(Clone)]
pub struct AppImageStore {
    list: gio::ListStore,
}

impl AppImageStore {
    pub fn new() -> Self {
        let store = Self {
            list: gio::ListStore::new::<AppImageAppObject>(),
        };
        store.reload();
        store
    }

    pub fn list(&self) -> gio::ListStore {
        self.list.clone()
    }

    pub fn reload(&self) {
        let objects: Vec<_> = list_integrated()
            .into_iter()
            .map(AppImageAppObject::new)
            .collect();
        self.list.splice(0, self.list.n_items(), &objects);
    }

    pub fn integrate_and_reload(&self, path: &Path) -> Result<(), String> {
        integrate(path)?;
        self.reload();
        Ok(())
    }

    /// Reloads the list regardless of outcome, so a partial failure (the
    /// desktop entry removed but the AppImage file itself left behind,
    /// say) is still reflected rather than leaving a stale row.
    pub fn remove_and_reload(&self, app: &AppImageApp) -> Result<(), String> {
        let result = remove(app);
        self.reload();
        result
    }
}

impl Default for AppImageStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn scratch_dir_is_unique_exclusive_and_private() {
        let first = unique_scratch_dir("caerus-appimage-test-scratch").unwrap();
        let second = unique_scratch_dir("caerus-appimage-test-scratch").unwrap();
        assert_ne!(first, second, "two allocations must never collide");
        for dir in [&first, &second] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o700,
                "scratch dir must not be group/world accessible"
            );
        }
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn scratch_space_is_disk_backed_not_the_runtime_tmpfs() {
        assert_eq!(
            scratch_base_from(Some("/c".into()), Some("/h".into())),
            PathBuf::from("/c/caerus")
        );
        assert_eq!(
            scratch_base_from(None, Some("/h".into())),
            PathBuf::from("/h/.cache/caerus")
        );
        assert_eq!(scratch_base_from(None, None), std::env::temp_dir());
    }

    fn removal_fixture(tag: &str) -> (PathBuf, AppImageApp) {
        let root = std::env::temp_dir().join(format!(
            "caerus-appimage-remove-order-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let app = AppImageApp {
            desktop_path: root.join("app.desktop"),
            appimage_path: root.join("app.AppImage"),
            icon_path: Some(root.join("app.png")),
            ..AppImageApp::default()
        };
        for path in [&app.desktop_path, &app.appimage_path] {
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::write(app.icon_path.as_ref().unwrap(), b"x").unwrap();
        (root, app)
    }

    #[test]
    fn failing_to_trash_the_appimage_keeps_its_desktop_entry_for_a_retry() {
        let (root, app) = removal_fixture("fail");
        let appimage = app.appimage_path.clone();
        let result = remove_with(&app, |path| {
            if path == appimage {
                Err("trash refused".into())
            } else {
                std::fs::remove_file(path).map_err(|e| e.to_string())
            }
        });
        assert!(result.is_err());
        assert!(
            app.desktop_path.exists(),
            "the entry that lists the app must survive so removal can be retried"
        );
        assert!(app.icon_path.as_ref().unwrap().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removal_trashes_the_appimage_before_its_entry_and_icon() {
        let (root, app) = removal_fixture("order");
        let order = RefCell::new(Vec::new());
        remove_with(&app, |path| {
            order.borrow_mut().push(path.to_path_buf());
            std::fs::remove_file(path).map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(
            order.into_inner(),
            [
                app.appimage_path.clone(),
                app.desktop_path.clone(),
                app.icon_path.clone().unwrap()
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    struct TestEnv {
        root: PathBuf,
        prev_home: Option<std::ffi::OsString>,
        prev_xdg: Option<std::ffi::OsString>,
        prev_cache: Option<std::ffi::OsString>,
    }

    impl TestEnv {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("caerus-appimage-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("home")).unwrap();
            let prev_home = std::env::var_os("HOME");
            let prev_xdg = std::env::var_os("XDG_DATA_HOME");
            let prev_cache = std::env::var_os("XDG_CACHE_HOME");
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
            std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));
            Self {
                root,
                prev_home,
                prev_xdg,
                prev_cache,
            }
        }

        fn source_dir(&self) -> PathBuf {
            self.root.join("downloads")
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            for (key, value) in [
                ("HOME", self.prev_home.take()),
                ("XDG_DATA_HOME", self.prev_xdg.take()),
                ("XDG_CACHE_HOME", self.prev_cache.take()),
            ] {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn write_fixture_appimage(path: &Path, desktop_body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    cat > squashfs-root/app.desktop <<'DESKTOP_EOF'\n{desktop_body}\nDESKTOP_EOF\n    printf 'PNGFAKE' > squashfs-root/icon.png\n    ;;\n  *) exit 1 ;;\nesac\n"
        );
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    const DESKTOP_WITH_ICON: &str =
        "[Desktop Entry]\nType=Application\nName=Fixture App\nIcon=icon\nExec=AppRun\n";
    const DESKTOP_WITHOUT_ICON: &str =
        "[Desktop Entry]\nType=Application\nName=Fixture App\nExec=AppRun\n";

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn scratch_dir_is_cleaned_up_when_destination_creation_fails() {
        let env = TestEnv::new("leak");
        let path = env.source_dir().join("Leaky.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        // Make `~/Applications` uncreatable: a plain file sits where the
        // directory needs to go, so `create_dir_all` fails.
        std::fs::write(home_applications_dir(), b"not a directory").unwrap();

        let before: Vec<_> = std::fs::read_dir(scratch_base_dir())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with("caerus-appimage-")
                    })
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default();

        assert!(integrate(&path).is_err());

        let after: Vec<_> = std::fs::read_dir(scratch_base_dir())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with("caerus-appimage-")
                    })
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            before, after,
            "a failed integrate() must not leave its scratch directory behind"
        );
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn colliding_sanitized_ids_get_disambiguated() {
        let env = TestEnv::new("collide");
        let first_path = env.source_dir().join("My App.AppImage");
        let second_path = env.source_dir().join("my-app.AppImage");
        write_fixture_appimage(&first_path, DESKTOP_WITH_ICON);
        write_fixture_appimage(&second_path, DESKTOP_WITH_ICON);

        let first = integrate(&first_path).unwrap();
        let second = integrate(&second_path).unwrap();
        assert_ne!(first.desktop_path, second.desktop_path);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn same_file_name_from_different_sources_does_not_overwrite_the_first_install() {
        let env = TestEnv::new("dest-collide");
        let first_path = env.source_dir().join("dir-a/App.AppImage");
        let second_path = env.source_dir().join("dir-b/App.AppImage");
        write_fixture_appimage(&first_path, DESKTOP_WITH_ICON);
        write_fixture_appimage(&second_path, DESKTOP_WITH_ICON);

        let first = integrate(&first_path).unwrap();
        let second = integrate(&second_path).unwrap();
        assert_ne!(
            first.appimage_path, second.appimage_path,
            "two different AppImages that share a file name must not land on the same destination file"
        );
        assert!(
            first.appimage_path.exists(),
            "integrating the second AppImage must not overwrite the first one's installed file"
        );
        assert!(second.appimage_path.exists());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn integration_succeeds_without_an_icon() {
        let env = TestEnv::new("no-icon");
        let path = env.source_dir().join("NoIcon.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);

        let app = integrate(&path).unwrap();
        assert_eq!(app.icon_path, None);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn list_integrated_skips_stale_entries() {
        let env = TestEnv::new("stale");
        std::fs::create_dir_all(applications_dir()).unwrap();
        std::fs::write(
            applications_dir().join("stale.desktop"),
            "[Desktop Entry]\nType=Application\nName=Gone\nX-Caerus-AppImagePath=/does/not/exist.AppImage\nX-Caerus-UpdateSource=\nX-Caerus-Version=\n",
        )
        .unwrap();

        assert!(list_integrated().iter().all(|a| a.appimage_path.exists()));
        drop(env);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn invalid_appimage_fails_cleanly_without_partial_state() {
        let env = TestEnv::new("invalid");
        let bogus = env.source_dir().join("not-an-appimage.AppImage");
        std::fs::create_dir_all(bogus.parent().unwrap()).unwrap();
        std::fs::write(&bogus, b"not an appimage at all").unwrap();
        std::fs::set_permissions(&bogus, std::fs::Permissions::from_mode(0o755)).unwrap();

        let before = list_integrated().len();
        assert!(integrate(&bogus).is_err());
        assert_eq!(list_integrated().len(), before);
        assert!(bogus.exists());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn remove_deletes_desktop_icon_and_appimage_file() {
        let env = TestEnv::new("remove");
        let path = env.source_dir().join("Removable.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);

        let app = integrate(&path).unwrap();
        remove(&app).unwrap();
        assert!(!app.desktop_path.exists());
        assert!(!app.appimage_path.exists());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn store_reload_reflects_integrated_apps() {
        let env = TestEnv::new("store");
        let path = env.source_dir().join("Stored.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);

        let store = AppImageStore::new();
        assert_eq!(store.list().n_items(), 0);
        store.integrate_and_reload(&path).unwrap();
        assert_eq!(store.list().n_items(), 1);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn failed_removal_keeps_the_row_so_it_can_be_retried() {
        let env = TestEnv::new("remove-partial-fail");
        let path = env.source_dir().join("Partial.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);

        let store = AppImageStore::new();
        store.integrate_and_reload(&path).unwrap();
        assert_eq!(store.list().n_items(), 1);
        let app = list_integrated().remove(0);

        // Deny write on ~/Applications so the AppImage file itself cannot
        // be unlinked or trashed, forcing `remove()` to return Err.
        std::fs::set_permissions(
            home_applications_dir(),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();

        let result = store.remove_and_reload(&app);
        std::fs::set_permissions(
            home_applications_dir(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        // SAFETY: geteuid has no preconditions and only reads the process
        // credentials.
        if unsafe { libc::geteuid() } == 0 {
            // Root bypasses the directory's write-permission check, so the
            // delete (or `gio trash`'s rename) succeeds anyway and the
            // injected failure this test relies on never happens — this CI
            // job's container runs as root. There's no portable way to make
            // a file undeletable by root without a capability this
            // container doesn't grant (e.g. CAP_LINUX_IMMUTABLE for
            // `chattr +i`), so the only thing left to check here is that the
            // list still reflects the removal.
            assert_eq!(store.list().n_items(), 0);
            return;
        }
        assert!(result.is_err(), "removal of the AppImage file must fail");
        assert_eq!(
            store.list().n_items(),
            1,
            "the desktop entry must survive so the row stays and removal can be retried"
        );
    }

    fn write_script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn extraction_asks_only_for_the_desktop_entry_and_icon() {
        let env = TestEnv::new("patterns");
        let log = env.root.join("patterns.log");
        let path = env.source_dir().join("Big.AppImage");
        // Honors the pattern like the real runtime does: unpacks only what
        // it was asked for, and records every request.
        write_script(
            &path,
            &format!(
                "[ \"$1\" = --appimage-extract ] || exit 1\n\
                 printf '%s\\n' \"$2\" >> '{log}'\n\
                 mkdir -p squashfs-root/usr/share/icons\n\
                 case \"$2\" in\n\
                   '*.desktop') printf '{DESKTOP_WITH_ICON}' > squashfs-root/app.desktop ;;\n\
                   'icon.*') ln -s usr/share/icons/real.png squashfs-root/icon.png ;;\n\
                   usr/share/icons/real.png) printf PNG > squashfs-root/usr/share/icons/real.png ;;\n\
                   *) exit 2 ;;\n\
                 esac\n",
                log = log.display(),
            ),
        );

        let app = integrate(&path).unwrap();
        let requested = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            requested.lines().collect::<Vec<_>>(),
            ["*.desktop", "icon.*", "usr/share/icons/real.png"],
            "never unpack the whole image"
        );
        assert!(
            app.icon_path.is_some(),
            "an icon symlinked into usr/ must still be found"
        );
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn extraction_failure_reports_the_real_reason() {
        let env = TestEnv::new("extract-fail");
        let path = env.source_dir().join("Full.AppImage");
        write_script(&path, "echo 'write: No space left on device' >&2\nexit 3\n");
        let error = integrate(&path).unwrap_err();
        assert!(error.contains("No space left on device"), "{error}");
        assert!(error.contains('3'), "{error}");
    }
}
