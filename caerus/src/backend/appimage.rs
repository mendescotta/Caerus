//! Integrates, lists, and removes locally managed AppImages: extracts each
//! one's embedded desktop entry and icon, moves it into `~/Applications`,
//! and writes a `.desktop` file carrying Caerus's own vendor keys so later
//! listing needs no separate state file.

use crate::backend::appimage_desktop::{
    parse_desktop_entry, write_desktop_entry, DesktopEntryFields,
};
use crate::backend::appimage_elf::{read_upd_info_from_path, squashfs_offset};
use crate::backend::appimage_launch::{self, LaunchOptions};
use crate::backend::appimage_update::picks_exactly;
use crate::backend::appimage_update_source::{
    embedded_info_to_source, format_update_source, parse_update_source, UpdateSource,
};
use gio::prelude::*;
use glib::subclass::prelude::*;
use std::cell::RefCell;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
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

/// Unlike `flatpak_available()`, this is not a runtime probe — the feature
/// has no external binary to check for — but the nav entry still needs to
/// know, at compile time, whether this module or its stub is active.
pub fn appimage_available() -> bool {
    true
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
        .filter(|p| p.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|h| h.is_absolute())
                .map(|h| h.join(".cache"))
        })
        .map_or_else(std::env::temp_dir, |cache| cache.join("caerus"))
}

fn scratch_base_dir() -> PathBuf {
    scratch_base_from(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME"))
}

/// Creates a fresh, exclusively-owned scratch directory, mode 0700, under
/// `scratch_base_dir()` (created 0700 first if missing).
/// Uses `create_dir` (never `create_dir_all`) so a pre-existing path —
/// planted by another local user as a symlink or directory in a shared
/// `/tmp` — is never silently reused; a name collision retries with a
/// fresh one instead.
pub(crate) fn unique_scratch_dir(prefix: &str) -> std::io::Result<PathBuf> {
    unique_scratch_dir_at(&scratch_base_dir(), prefix)
}

fn unique_scratch_dir_at(base: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    if base != std::env::temp_dir() {
        builder.recursive(true).create(base)?;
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

/// Removes what a Caerus that was killed or quit halfway left in the cache
/// directory. Only downloads and extractions: the hidden files next to an
/// installed AppImage may be the user's own.
pub fn sweep_scratch() {
    let base = scratch_base_dir();
    // Never the shared temp directory `scratch_base_dir` can fall back to.
    if base != std::env::temp_dir() {
        sweep_scratch_in(&base);
    }
}

fn sweep_scratch_in(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(scratch_owner) else {
            continue;
        };
        if Path::new("/proc/self").exists() && !Path::new(&format!("/proc/{pid}")).exists() {
            let path = entry.path();
            let _ = match entry.file_type() {
                Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(path),
                _ => std::fs::remove_file(path),
            };
        }
    }
}

/// The process that made a scratch directory (`caerus-appimage-hub-PID-…`)
/// or a partial download (`.NAME.part-PID-…`); `None` for any other name.
fn scratch_owner(name: &str) -> Option<u32> {
    let rest = [
        "caerus-appimage-update-",
        "caerus-appimage-hub-",
        "caerus-appimage-extract-",
    ]
    .iter()
    .find_map(|prefix| name.strip_prefix(prefix))
    .or_else(|| Some(name.strip_prefix('.')?.rsplit_once(".part-")?.1))?;
    rest.split('-').next()?.parse().ok()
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

/// Held while Caerus allocates ids and commits files, so two writers (two
/// windows, or an add, update or removal racing) cannot pick the same id or interleave
/// their renames. Released when dropped.
fn writer_lock() -> Result<std::fs::File, String> {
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
fn operation_tag() -> String {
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
fn write_new_file(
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
        let _ = std::fs::remove_file(path);
    }
    written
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

/// Picks an id for `file_name`, disambiguating with a numeric suffix
/// against every id already in use — both the destination AppImage file
/// name and the desktop file name are derived from this id, so a unique id
/// guarantees integrating a second, differently-sourced AppImage never
/// overwrites a first one that happens to share a file name. Checks both
/// names an id produces: a leftover `<id>.<extension>` with no matching
/// `.desktop` entry (from an interrupted previous integration, say) must
/// still block reuse of that id, or it would be silently overwritten.
fn allocate_id(file_name: &str, extension: &str) -> String {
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

const ICON_EXTENSIONS: [&str; 3] = ["png", "svg", "xpm"];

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
        if ICON_EXTENSIONS.contains(&ext.as_str()) {
            return Some((direct, ext));
        }
    }
    for ext in ICON_EXTENSIONS {
        let candidate = squashfs_root.join(format!("{icon_value}.{ext}"));
        if inside(&candidate) {
            return Some((candidate, ext.to_string()));
        }
    }
    None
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
        let _ = std::fs::remove_file(to);
    }
    result
}

/// Runs the AppImage's own `--appimage-extract <pattern>` in `dir`,
/// unpacking only the matching paths into `dir/squashfs-root`. On failure
/// the error carries the exit status and the runtime's last stderr line
/// (a full disk, say), not a guess.
///
/// Bounded by `EXTRACT_TIMEOUT`: the runtime is the AppImage's own code, so
/// one that never exits (or isn't a well-behaved runtime) is killed rather
/// than leaving the integration, and the Add button, waiting forever.
enum Extractor<'a> {
    Static(&'a Path, u64),
    Runtime(&'a Path),
}

impl Extractor<'_> {
    fn extract(&self, dir: &Path, pattern: &str) -> Result<(), String> {
        match self {
            Self::Static(path, offset) => extract_matching_static(path, dir, pattern, *offset),
            Self::Runtime(path) => extract_matching_running(path, dir, pattern),
        }
    }
}

/// Where `source`'s squashfs image starts, if it can be read without running
/// the AppImage: `unsquashfs` is installed and the image's `hsqs` magic sits
/// where the ELF header says.
fn static_offset(source: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    which_tool("unsquashfs")?;
    let offset = squashfs_offset(source)?;
    let mut magic = [0u8; 4];
    let mut file = std::fs::File::open(source).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut magic).ok()?;
    (&magic == b"hsqs").then_some(offset)
}

fn which_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Whether adding `source` has to run its code. False when the metadata can
/// be read from the image with `unsquashfs`, so the user is not asked to
/// trust a program that is never started.
pub fn extraction_runs_the_appimage(source: &Path) -> bool {
    static_offset(source).is_none()
}

/// Reads matching paths out of the squashfs image with `unsquashfs`, which
/// parses data and never executes it.
fn extract_matching_static(
    source: &Path,
    dir: &Path,
    pattern: &str,
    offset: u64,
) -> Result<(), String> {
    let output = Command::new("unsquashfs")
        .args(["-no-progress", "-force", "-offset"])
        .arg(offset.to_string())
        .arg("-dest")
        .arg(dir.join("squashfs-root"))
        .arg(source)
        .arg(pattern)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run unsquashfs: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "could not read {}: unsquashfs {}: {}",
        source.display(),
        output.status,
        stderr.lines().last().unwrap_or("").trim()
    ))
}

/// Runs the AppImage's own `--appimage-extract`; only used when the image
/// cannot be read statically.
fn extract_matching_running(source: &Path, dir: &Path, pattern: &str) -> Result<(), String> {
    use std::io::Read;
    let mut child = Command::new(source)
        .arg("--appimage-extract")
        .arg(pattern)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", source.display()))?;
    // Drained on its own thread so a chatty runtime can't block on a full
    // pipe; only the tail is kept, for the error message.
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    if let Some(mut pipe) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut tail = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > 16 * 1024 {
                    tail.drain(..tail.len() - 16 * 1024);
                }
            }
            let _ = stderr_tx.send(tail);
        });
    }
    let deadline = std::time::Instant::now() + EXTRACT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} did not finish extracting within {} seconds",
                    source.display(),
                    EXTRACT_TIMEOUT.as_secs()
                ));
            }
            Err(e) => {
                // Never leave the runtime extracting unsupervised.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for {}: {e}", source.display()));
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    // A runtime that left a child holding stderr open mustn't hang us here.
    let stderr = stderr_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr);
    let reason = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it may not be an AppImage");
    Err(format!(
        "could not extract {} ({status}): {reason}",
        source.display()
    ))
}

const EXTRACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Whether `path` starts like an AppImage: an ELF file whose header carries
/// the AppImage magic `AI` and a type byte of 1 or 2 at offset 8. Test
/// builds also accept `#!` scripts, which the test suite uses as stand-in
/// runtimes.
pub(crate) fn has_appimage_magic(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 11];
    let Ok(()) = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut header)) else {
        return false;
    };
    let elf = header[..4] == *b"\x7fELF";
    let appimage = elf && header[8..10] == *b"AI" && matches!(header[10], 1 | 2);
    appimage || (elf && is_legacy_type1(path)) || (cfg!(test) && header.starts_with(b"#!"))
}

/// Type-1 AppImages built before the `AI\x01` magic existed are an ELF
/// runtime followed by an ISO 9660 image, whose `CD001` signature sits at
/// byte 32769.
fn is_legacy_type1(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let mut signature = [0u8; 5];
    std::fs::File::open(path)
        .and_then(|mut f| {
            f.seek(SeekFrom::Start(32769))?;
            f.read_exact(&mut signature)
        })
        .is_ok_and(|()| signature == *b"CD001")
}

/// `path`'s extension when it is a plain one (ASCII letters and digits,
/// at most 16), otherwise `AppImage`: it becomes part of the installed
/// file name and so of the launcher's `Exec=` line.
fn safe_extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .filter(|e| valid_extension(e))
        .unwrap_or("AppImage")
        .to_string()
}

fn valid_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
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
    let has_image_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ICON_EXTENSIONS.contains(&ext));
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

/// Follows `relative` (a path under the image root that a pattern
/// extraction already unpacked) through up to a few symlink hops, unpacking
/// each link's target in turn, since a pattern extraction leaves a link
/// to a nested file dangling. Returns the last path reached; a hop that
/// would leave the image or can't be extracted stops the walk there.
fn follow_links(source: &Extractor<'_>, dir: &Path, mut relative: PathBuf) -> PathBuf {
    let root = dir.join("squashfs-root");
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
        if source.extract(dir, pattern).is_err() {
            break;
        }
        relative = next;
    }
    relative
}

/// Extracts the icon `icon` names. Root-level icons are often symlinks
/// into `usr/share/icons`, which are followed (see `follow_links`).
fn extract_icon(source: &Extractor<'_>, dir: &Path, icon: &str) -> Option<(PathBuf, String)> {
    let root = dir.join("squashfs-root");
    source.extract(dir, &icon_pattern(icon)?).ok()?;
    for candidate in std::iter::once(PathBuf::from(icon))
        .chain(ICON_EXTENSIONS.map(|ext| PathBuf::from(format!("{icon}.{ext}"))))
    {
        follow_links(source, dir, candidate);
    }
    resolve_icon(&root, icon)
}

/// Reads the root desktop entry `name`. It may be a symlink into
/// `usr/share/applications`, which is followed (see `follow_links`); the
/// file finally read must be a regular file inside the image.
fn read_desktop_entry(source: &Extractor<'_>, dir: &Path, name: &Path) -> Option<String> {
    let root = dir.join("squashfs-root");
    let real_root = root.canonicalize().ok()?;
    let target = follow_links(source, dir, name.to_path_buf());
    let real = root.join(target).canonicalize().ok()?;
    if !real.starts_with(&real_root) || !real.is_file() {
        return None;
    }
    std::fs::read_to_string(real).ok()
}

/// An AppImage whose desktop entry and icon were extracted and checked,
/// before anything is installed. Holds the scratch directory open.
struct Extracted {
    entry: crate::backend::appimage_desktop::DesktopEntry,
    icon: Option<(PathBuf, String)>,
    _scratch: ScratchGuard,
    /// A second private directory when the scratch one is on a `noexec` mount.
    _runner_scratch: Option<ScratchGuard>,
}

/// Whether programs can be executed from `dir`'s filesystem, from the mount
/// options in `/proc/self/mountinfo` (the longest matching mount point wins).
/// Unreadable mount data counts as allowed; a real failure then surfaces
/// when the copy is started.
fn dir_allows_exec(dir: &Path) -> bool {
    let Ok(dir) = dir.canonicalize() else {
        return true;
    };
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return true;
    };
    let unescape = |field: &str| field.replace("\\040", " ");
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mount_point = PathBuf::from(unescape(fields.nth(4)?));
            let options = fields.next()?;
            dir.starts_with(&mount_point)
                .then(|| (mount_point.components().count(), options))
        })
        .max_by_key(|(depth, _)| *depth)
        .is_none_or(|(_, options)| !options.split(',').any(|o| o == "noexec"))
}

/// A private directory that can run programs: `preferred` when its mount
/// allows it, otherwise a new 0700 directory under the runtime or temp dir.
fn exec_capable_runner_dir(preferred: &Path) -> Result<(PathBuf, Option<ScratchGuard>), String> {
    use std::os::unix::fs::DirBuilderExt;
    if dir_allows_exec(preferred) {
        return Ok((preferred.to_path_buf(), None));
    }
    let bases = [
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        Some(std::env::temp_dir()),
    ];
    for base in bases.into_iter().flatten().filter(|b| dir_allows_exec(b)) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = base.join(format!(
            "caerus-runner-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if std::fs::DirBuilder::new().mode(0o700).create(&dir).is_ok() {
            return Ok((dir.clone(), Some(ScratchGuard(dir))));
        }
    }
    Err(
        "no private directory that allows running programs was found \
         (the cache directory is mounted noexec)"
            .to_string(),
    )
}

/// Extracts only `source_path`'s root desktop entry and its icon (never
/// the whole image). Fails, touching nothing, if the file can't be
/// extracted or carries no desktop entry.
fn extract(source_path: &Path, allow_runtime: bool) -> Result<Extracted, String> {
    use std::os::unix::fs::OpenOptionsExt;
    // Extraction runs the file itself, so never run one that isn't an
    // AppImage: an arbitrary program or script renamed `.AppImage` would
    // otherwise execute just by being added.
    if !has_appimage_magic(source_path) {
        return Err(format!("{} is not an AppImage", source_path.display()));
    }
    // Reading the desktop entry means running the AppImage's own runtime, so
    // run a private copy: the user's file keeps its mode (browser downloads
    // are typically 0644 and stay that way if integration fails), and the
    // executable bit is only set on the staged file at commit.
    let tmp_dir = unique_scratch_dir("caerus-appimage-extract")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let scratch = ScratchGuard(tmp_dir.clone());
    let mut runner_scratch = None;
    let runner;
    // A squashfs image is read in place by `unsquashfs`: no copy is needed
    // because nothing is started.
    let extractor = if let Some(offset) = static_offset(source_path) {
        Extractor::Static(source_path, offset)
    } else {
        if !allow_runtime {
            return Err(
                "The AppImage now requires execution. Add it again to review this change.".into(),
            );
        }
        let (runner_dir, guard) = exec_capable_runner_dir(&tmp_dir)?;
        runner_scratch = guard;
        runner = runner_dir.join("runner.AppImage");
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&runner)
            .map_err(|e| format!("could not stage {}: {e}", source_path.display()))?;
        let mut input = std::fs::File::open(source_path)
            .map_err(|e| format!("could not read {}: {e}", source_path.display()))?;
        std::io::copy(&mut input, &mut out)
            .map_err(|e| format!("could not stage {}: {e}", source_path.display()))?;
        Extractor::Runtime(&runner)
    };
    let work_dir = tmp_dir.join("work");
    std::fs::create_dir(&work_dir)
        .map_err(|e| format!("could not create {}: {e}", work_dir.display()))?;
    let tmp_dir = work_dir;
    extractor.extract(&tmp_dir, "*.desktop")?;

    let squashfs_root = tmp_dir.join("squashfs-root");
    let desktop_file = std::fs::read_dir(&squashfs_root)
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .find(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("desktop"))
        })
        .map(|e| PathBuf::from(e.file_name()));
    let Some(desktop_file) = desktop_file else {
        return Err(format!(
            "no desktop entry found inside {}",
            source_path.display()
        ));
    };
    let Some(desktop_contents) = read_desktop_entry(&extractor, &tmp_dir, &desktop_file) else {
        return Err(format!(
            "could not read the desktop entry inside {}",
            source_path.display()
        ));
    };
    let entry = parse_desktop_entry(&desktop_contents);
    let icon = entry
        .icon
        .as_deref()
        .and_then(|icon| extract_icon(&extractor, &tmp_dir, icon));
    Ok(Extracted {
        entry,
        icon,
        _scratch: scratch,
        _runner_scratch: runner_scratch,
    })
}

/// Where and how `install` puts an extracted AppImage.
struct InstallTarget<'a> {
    /// Names the desktop entry, the icon and the AppImage file.
    id: &'a str,
    update_source: &'a str,
    version: &'a str,
    revision: &'a str,
    launch: &'a LaunchOptions,
    /// Copy `source_path` instead of moving it, leaving it where it is.
    keep_source: bool,
    /// The integration this install replaces in place (an update), if any.
    replacing: Option<&'a AppImageApp>,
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
fn install(
    source_path: &Path,
    extracted: &Extracted,
    target: &InstallTarget,
) -> Result<AppImageApp, String> {
    let id = target.id;
    let name = extracted
        .entry
        .name
        .clone()
        .unwrap_or_else(|| id.to_string());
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
        let _ = std::fs::remove_file(&desktop_staged);
        if let Some(staged) = &icon_staged {
            let _ = std::fs::remove_file(staged);
        }
        if appimage_moved {
            if target.keep_source {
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
            update_source: target.update_source,
            version: target.version,
            revision: target.revision,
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
        let _ = std::fs::remove_file(backup);
        if let Err(e) =
            std::fs::hard_link(dest, backup).or_else(|_| std::fs::copy(dest, backup).map(|_| ()))
        {
            let restore = discard_staged(true).unwrap_or_default();
            for (_, backup) in &backups {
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
                let _ = std::fs::remove_file(icon);
            }
        }
        // A binary with no backup (a fresh install, or an update whose old
        // file had gone missing) was published by this operation: unpublish it.
        let appimage_backed_up = backups.iter().any(|(dest, _)| dest == &appimage_dest);
        if !appimage_backed_up && target.keep_source {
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
        update_source: target.update_source.to_string(),
        version: target.version.to_string(),
        revision: target.revision.to_string(),
        launch: target.launch.clone(),
    })
}

fn extension_of(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

/// Extracts `source_path`'s embedded desktop entry and icon, moves it into
/// `~/Applications` under a fresh id, and writes the generated `.desktop`
/// file. Fails cleanly (nothing moved, nothing written) if extraction
/// itself fails.
///
/// A symlinked `source_path` integrates a copy of the file it resolves to,
/// leaving both the link and its target alone: moving the link would carry
/// a relative target into `~/Applications`, where it dangles, and moving
/// the target would pull it out from under whatever else uses it (or fail
/// outright in a read-only folder). An AppImage that is already integrated,
/// directly or through a link, is refused rather than moved to a new id,
/// which would break the existing launcher.
#[cfg(test)]
pub fn integrate(source_path: &Path) -> Result<AppImageApp, String> {
    integrate_with_consent(source_path, true)
}

pub fn integrate_with_consent(
    source_path: &Path,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let _lock = writer_lock()?;
    let resolved = source_path
        .canonicalize()
        .map_err(|e| format!("could not open {}: {e}", source_path.display()))?;
    if !resolved.is_file() {
        return Err(format!("{} is not an AppImage file", source_path.display()));
    }
    if let Some(existing) = list_integrated()
        .into_iter()
        .find(|app| app.appimage_path.canonicalize().ok().as_ref() == Some(&resolved))
    {
        return Err(format!("{} is already integrated", existing.name));
    }
    let is_link = source_path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    integrate_file(&resolved, is_link, allow_runtime)
}

fn integrate_file(
    source_path: &Path,
    keep_source: bool,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let update_source = update_source_for(source_path, "");
    integrate_as(
        source_path,
        keep_source,
        allow_runtime,
        &update_source,
        "",
        "",
    )
}

/// The update source to record for the AppImage at `path`: its embedded
/// update information when it has some, `fallback` otherwise. An empty
/// `.upd_info` section (appimagetool's own AppImage has one) is none.
fn update_source_for(path: &Path, fallback: &str) -> String {
    read_upd_info_from_path(path)
        .filter(|raw| !raw.trim().is_empty())
        .map_or_else(
            || fallback.to_owned(),
            |raw| format_update_source(&embedded_info_to_source(&raw)),
        )
}

/// The update source to record for a download from `fallback`'s release
/// stream (an AppImageHub install) of release `tag`, whose assets are named
/// `release_assets`. The install records that tag as its version, so
/// embedded update information is only kept when it follows the same
/// stream: the same GitHub repository and tag, with a pattern that an
/// update check on `arch` would resolve to exactly the downloaded asset.
/// Anything else (a pinned older tag, another repository, a non-GitHub
/// transport, a generic pattern that also matches a sibling product) would
/// check a different release or fail, so `fallback` is kept instead.
fn update_source_for_download(
    path: &Path,
    fallback: &str,
    asset_name: &str,
    release_assets: &[&str],
    tag: &str,
    arch: &str,
) -> String {
    let embedded = update_source_for(path, "");
    let same_stream = match (
        parse_update_source(&embedded),
        parse_update_source(fallback),
    ) {
        (
            UpdateSource::GitHub {
                owner,
                repo,
                tag: embedded_tag,
                asset_glob,
            },
            UpdateSource::GitHub {
                owner: fallback_owner,
                repo: fallback_repo,
                tag: fallback_tag,
                ..
            },
        ) => {
            owner.eq_ignore_ascii_case(&fallback_owner)
                && repo.eq_ignore_ascii_case(&fallback_repo)
                && embedded_tag == fallback_tag
                && picks_exactly(&asset_glob, asset_name, release_assets, tag, arch)
        }
        _ => false,
    };
    if same_stream {
        embedded
    } else {
        fallback.to_owned()
    }
}

fn integrate_as(
    source_path: &Path,
    keep_source: bool,
    allow_runtime: bool,
    update_source: &str,
    version: &str,
    revision: &str,
) -> Result<AppImageApp, String> {
    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "AppImage path has no file name".to_string())?
        .to_string();
    let extracted = extract(source_path, allow_runtime)?;
    let extension = safe_extension(source_path);
    let id = allocate_id(&file_name, &extension);
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id: &id,
            update_source,
            version,
            revision,
            launch: &LaunchOptions::default(),
            keep_source,
            replacing: None,
        },
    )
}

/// Integrates a file Caerus downloaded itself (an AppImageHub install),
/// moving it into place. `version` and `revision` are the release tag and
/// asset revision it came from, as after an update.
pub fn integrate_download(
    path: &Path,
    fallback_source: &str,
    release_assets: &[&str],
    version: &str,
    revision: &str,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let _lock = writer_lock()?;
    let asset_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let update_source = update_source_for_download(
        path,
        fallback_source,
        asset_name,
        release_assets,
        version,
        std::env::consts::ARCH,
    );
    integrate_as(
        path,
        false,
        allow_runtime,
        &update_source,
        version,
        revision,
    )
}

fn verify_current_install(app: &AppImageApp) -> Result<(), String> {
    if app.desktop_path.parent() != Some(applications_dir().as_path())
        || extension_of(&app.desktop_path) != "desktop"
    {
        return Err("the desktop entry is outside Caerus's applications directory".into());
    }
    read_integrated(&app.desktop_path)
        .filter(|current| current == app)
        .map(|_| ())
        .ok_or_else(|| {
            "the installed desktop entry or AppImage changed; reload and try again".into()
        })
}

fn check_replacement_target(app: &AppImageApp) -> Result<(), String> {
    verify_current_install(app)?;
    if !is_managed_binary(app) {
        return Err(format!(
            "{} is not a regular Caerus-managed AppImage; remove its launcher and add it again",
            app.appimage_path.display()
        ));
    }
    Ok(())
}

pub(crate) fn update_needs_runtime(app: &AppImageApp, source: &Path) -> Result<bool, String> {
    let _lock = writer_lock()?;
    check_replacement_target(app)?;
    if !has_appimage_magic(source) {
        return Err("the downloaded update is not an AppImage".into());
    }
    Ok(extraction_runs_the_appimage(source))
}

/// Replaces `app` in place with the AppImage at `source_path`, keeping its
/// id, configured update source and install location, and recording
/// `version` and `revision`. The new file is extracted and checked first; if that fails,
/// the installed app is untouched.
pub(crate) fn replace(
    app: &AppImageApp,
    source_path: &Path,
    version: &str,
    revision: &str,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let id = app
        .desktop_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "the installed app has no desktop file name".to_string())?;
    {
        let _lock = writer_lock()?;
        check_replacement_target(app)?;
    }
    let extracted = extract(source_path, allow_runtime)?;
    let _lock = writer_lock()?;
    check_replacement_target(app)?;
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id,
            update_source: &app.update_source,
            version,
            revision,
            launch: &app.launch,
            keep_source: false,
            replacing: Some(app),
        },
    )
}

/// Stores `options` in `app`'s desktop entry and rewrites every `Exec=` line
/// to match, through a staged file renamed into place under the writer lock.
/// Nothing is written if the entry no longer matches `app` or an `Exec=`
/// line does not launch the AppImage.
pub fn set_launch_options(
    app: &AppImageApp,
    options: &LaunchOptions,
) -> Result<AppImageApp, String> {
    let options = options.validated()?;
    let _lock = writer_lock()?;
    verify_current_install(app)?;
    let (contents, metadata) = read_launcher(&app.desktop_path)
        .ok_or_else(|| "the desktop entry could not be read".to_string())?;
    let appimage_path = app.appimage_path.to_string_lossy();
    let updated =
        appimage_launch::apply_to_entry(&contents, &appimage_path, &app.launch, &options)?;
    let staged = app.desktop_path.with_file_name(format!(
        "{}.{}.tmp",
        app.desktop_path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        operation_tag()
    ));
    let written = write_new_file(&staged, &updated, Some(metadata.permissions()))
        .and_then(|()| std::fs::rename(&staged, &app.desktop_path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("could not write the desktop entry: {e}"));
    }
    read_integrated(&app.desktop_path)
        .ok_or_else(|| "the saved desktop entry could not be read back".to_string())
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

/// GTK model for snapshots collected by `list_integrated()`.
#[derive(Clone)]
pub struct AppImageStore {
    list: gio::ListStore,
}

impl AppImageStore {
    pub fn new() -> Self {
        Self {
            list: gio::ListStore::new::<AppImageAppObject>(),
        }
    }

    pub fn list(&self) -> gio::ListStore {
        self.list.clone()
    }

    pub fn replace_list(&self, apps: Vec<AppImageApp>) {
        let objects: Vec<_> = apps.into_iter().map(AppImageAppObject::new).collect();
        self.list.splice(0, self.list.n_items(), &objects);
    }

    #[cfg(test)]
    pub fn integrate_and_reload(&self, path: &Path) -> Result<(), String> {
        integrate(path)?;
        self.replace_list(list_integrated());
        Ok(())
    }

    /// Reloads the list regardless of outcome, so a partial failure (the
    /// desktop entry removed but the AppImage file itself left behind,
    /// say) is still reflected rather than leaving a stale row.
    #[cfg(test)]
    pub fn remove_and_reload(&self, app: &AppImageApp) -> Result<(), String> {
        let result = remove(app);
        self.replace_list(list_integrated());
        result
    }
}

impl Default for AppImageStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn vendor_key_keeps_unicode_whitespace_at_the_edges() {
        let contents = "[Desktop Entry]\nX-A = x\u{a0}\nX-B=  y \t\n";
        assert_eq!(vendor_key(contents, "X-A").as_deref(), Some("x\u{a0}"));
        assert_eq!(vendor_key(contents, "X-B").as_deref(), Some("y"));
    }

    #[test]
    fn noexec_mounts_are_detected_from_mountinfo() {
        let proc_noexec = std::fs::read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|m| {
                m.lines()
                    .find(|l| l.split_whitespace().nth(4) == Some("/proc"))
                    .map(|l| l.contains("noexec"))
            });
        if let Some(noexec) = proc_noexec {
            assert_eq!(!dir_allows_exec(Path::new("/proc")), noexec);
        }
        assert!(dir_allows_exec(Path::new("/nonexistent-caerus-dir")));
    }
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_files_with_the_appimage_magic_are_run() {
        let dir = std::env::temp_dir().join(format!("caerus-magic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let mut appimage = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
        appimage.resize(64, 0);
        assert!(has_appimage_magic(&file("type2", &appimage)));
        appimage[10] = 1;
        assert!(has_appimage_magic(&file("type1", &appimage)));
        let mut plain_elf = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00".to_vec();
        plain_elf.resize(64, 0);
        assert!(
            !has_appimage_magic(&file("elf", &plain_elf)),
            "an ordinary program"
        );
        let mut legacy = plain_elf.clone();
        legacy.resize(32769 + 5, 0);
        legacy[32769..].copy_from_slice(b"CD001");
        assert!(
            has_appimage_magic(&file("legacy", &legacy)),
            "a type-1 AppImage from before the magic"
        );
        assert!(!has_appimage_magic(&file("short", b"\x7fELF")));
        assert!(!has_appimage_magic(&dir.join("missing")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn installed_names_never_carry_odd_extensions_or_empty_ids() {
        assert_eq!(safe_extension(Path::new("/d/App.AppImage")), "AppImage");
        assert_eq!(safe_extension(Path::new("/d/App.appimage")), "appimage");
        assert_eq!(safe_extension(Path::new("/d/App.App$(x)Image")), "AppImage");
        assert_eq!(safe_extension(Path::new("/d/App")), "AppImage");
        assert_eq!(sanitize_id("★★★"), "");
    }

    #[test]
    fn the_sweep_removes_only_scratch_of_dead_processes() {
        let base = unique_scratch_dir_at(&std::env::temp_dir(), "caerus-test-sweep").unwrap();
        let _guard = ScratchGuard(base.clone());
        // Above the kernel's highest process id.
        let dead = 4_194_305;
        let live = std::process::id();
        let gone = [
            format!("caerus-appimage-hub-{dead}-0-a"),
            format!("caerus-appimage-update-{dead}-0-a"),
            format!("caerus-appimage-extract-{dead}-0-a"),
        ];
        let kept = [
            format!("caerus-appimage-hub-{live}-0-a"),
            "appimagehub-icons".to_string(),
            format!("other-{dead}-0-a"),
        ];
        for name in gone.iter().chain(&kept) {
            std::fs::create_dir(base.join(name)).unwrap();
            std::fs::write(base.join(name).join("file"), "x").unwrap();
        }
        let part = base.join(format!(".appimagehub-feed.json.part-{dead}-0"));
        // The name older versions used.
        let old_part = base.join(format!(".appimagehub-feed.json.part-{dead}"));
        std::fs::write(&part, "x").unwrap();
        std::fs::write(&old_part, "x").unwrap();
        std::fs::write(base.join("appimagehub-feed.json"), "x").unwrap();

        sweep_scratch_in(&base);

        assert!(gone.iter().all(|name| !base.join(name).exists()));
        assert!(!part.exists() && !old_part.exists());
        assert!(kept
            .iter()
            .all(|name| base.join(name).join("file").exists()));
        assert!(base.join("appimagehub-feed.json").exists());
    }

    #[test]
    fn scratch_dir_is_unique_exclusive_and_private() {
        let base = std::env::temp_dir();
        let first = unique_scratch_dir_at(&base, "caerus-appimage-test-scratch").unwrap();
        let second = unique_scratch_dir_at(&base, "caerus-appimage-test-scratch").unwrap();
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
    fn launch_entry_refuses_a_replaced_launcher() {
        let scratch = ScratchGuard(
            unique_scratch_dir_at(&std::env::temp_dir(), "caerus-appimage-test-launch").unwrap(),
        );
        let desktop_path = scratch.0.join("app.desktop");
        let entry = "[Desktop Entry]\nType=Application\nName=Sample\nExec=/bin/true\n";
        std::fs::write(&desktop_path, entry).unwrap();
        let app = AppImageApp {
            identity: InstallIdentity {
                desktop: FileIdentity::at(&desktop_path),
                binary: None,
            },
            desktop_path,
            name: "Sample".into(),
            ..Default::default()
        };
        assert_eq!(app.launch_entry().unwrap(), entry);

        let replacement = scratch.0.join("replacement.desktop");
        std::fs::write(&replacement, entry).unwrap();
        std::fs::rename(replacement, &app.desktop_path).unwrap();
        assert!(app.launch_entry().unwrap_err().contains("changed on disk"));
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
        for ignored in ["", "cache"] {
            assert_eq!(
                scratch_base_from(Some(ignored.into()), Some("/h".into())),
                PathBuf::from("/h/.cache/caerus"),
                "a relative XDG_CACHE_HOME ({ignored:?}) must be ignored"
            );
        }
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
    fn failing_to_trash_the_entry_or_icon_is_reported() {
        for (tag, failing) in [("entry", "app.desktop"), ("icon", "app.png")] {
            let (root, app) = removal_fixture(tag);
            let error = remove_with(&app, |path| {
                if path.ends_with(failing) {
                    Err(format!("could not move {} to the trash", path.display()))
                } else {
                    std::fs::remove_file(path).map_err(|e| e.to_string())
                }
            })
            .unwrap_err();
            assert!(error.contains(failing), "{error}");
            assert!(app.desktop_path.exists());
            remove_with(&app, |path| {
                if path.exists() {
                    std::fs::remove_file(path).map_err(|e| e.to_string())?;
                }
                Ok(())
            })
            .unwrap();
            assert!(!app.desktop_path.exists());
            assert!(!app.icon_path.as_ref().unwrap().exists());
            let _ = std::fs::remove_dir_all(root);
        }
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
                app.icon_path.clone().unwrap(),
                app.desktop_path.clone()
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    pub(crate) struct TestEnv {
        root: PathBuf,
        prev_home: Option<std::ffi::OsString>,
        prev_xdg: Option<std::ffi::OsString>,
        prev_cache: Option<std::ffi::OsString>,
    }

    impl TestEnv {
        pub(crate) fn new(tag: &str) -> Self {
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

    pub(crate) fn write_fixture_appimage(path: &Path, desktop_body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    cat > squashfs-root/app.desktop <<'DESKTOP_EOF'\n{desktop_body}\nDESKTOP_EOF\n    printf 'PNGFAKE' > squashfs-root/icon.png\n    ;;\n  *) exit 1 ;;\nesac\n"
        );
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub(crate) const DESKTOP_WITH_ICON: &str =
        "[Desktop Entry]\nType=Application\nName=Fixture App\nIcon=icon\nExec=AppRun\n";
    const DESKTOP_WITHOUT_ICON: &str =
        "[Desktop Entry]\nType=Application\nName=Fixture App\nExec=AppRun\n";

    /// An ELF header stub (section table ends at byte 64) followed by a real
    /// squashfs image, so the metadata is readable without running anything.
    /// `None` when `mksquashfs` is not installed.
    fn write_static_appimage(path: &Path, scratch: &Path) -> Option<()> {
        which_tool("mksquashfs")?;
        let root = scratch.join("image-root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("app.desktop"), DESKTOP_WITH_ICON).unwrap();
        std::fs::write(root.join("icon.png"), b"PNGSTATIC").unwrap();
        let image = scratch.join("image.squashfs");
        let _ = std::fs::remove_file(&image);
        let status = Command::new("mksquashfs")
            .arg(&root)
            .arg(&image)
            .args(["-noappend", "-quiet", "-no-progress"])
            .status()
            .ok()?;
        status.success().then_some(())?;
        let mut header = vec![0u8; 64];
        header[..4].copy_from_slice(b"\x7fELF");
        header[4] = 2; // 64-bit
        header[5] = 1; // little endian
        header[8..10].copy_from_slice(b"AI");
        header[10] = 2;
        header[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff
        header[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        header[60..62].copy_from_slice(&0u16.to_le_bytes()); // e_shnum
        let mut bytes = header;
        bytes.extend(std::fs::read(&image).unwrap());
        std::fs::write(path, bytes).unwrap();
        // Not executable: if anything tried to run it, it would fail loudly.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        Some(())
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn a_squashfs_appimage_is_read_without_running_it_or_changing_its_mode() {
        let env = TestEnv::new("static-read");
        let path = env.source_dir().join("Static.AppImage");
        if write_static_appimage(&path, &env.source_dir()).is_none()
            || which_tool("unsquashfs").is_none()
        {
            return; // squashfs-tools is not installed here
        }
        assert!(!extraction_runs_the_appimage(&path));
        let app = integrate(&path).expect("read straight from the image");
        assert_eq!(app.name, "Fixture App");
        assert_eq!(
            std::fs::read(app.icon_path.as_ref().unwrap()).unwrap(),
            b"PNGSTATIC"
        );
        // The installed copy is executable even though the download was 0644.
        let mode = std::fs::metadata(&app.appimage_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn integrate_download_records_the_fallback_source_and_version() {
        let env = TestEnv::new("integrate-download");
        let path = env.source_dir().join("App-1.0.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate_download(
            &path,
            "github:me/app@latest:App-*.AppImage",
            &["App-1.0.AppImage"],
            "v1.0",
            "7@x",
            true,
        )
        .unwrap();
        assert_eq!(app.update_source, "github:me/app@latest:App-*.AppImage");
        assert_eq!(app.version, "v1.0");
        assert_eq!(app.revision, "7@x");
        assert_eq!(app.name, "Fixture App");
        assert!(
            !path.exists(),
            "the download is moved into place, not copied"
        );
        assert!(app.appimage_path.is_file());
    }

    #[test]
    fn integrate_download_prefers_embedded_update_info() {
        let elf = crate::backend::appimage_elf::tests::build_test_elf64_le(&[(
            ".upd_info",
            b"gh-releases-zsync|a|b|latest|B-*.AppImage.zsync\0\0",
        )]);
        let path = std::env::temp_dir().join(format!(
            "caerus-appimage-embedded-{}.AppImage",
            std::process::id()
        ));
        std::fs::write(&path, elf).unwrap();
        assert_eq!(
            update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
            "github:a/b@latest:B-*.AppImage"
        );
        // An empty section (appimagetool ships one) is no update information.
        let empty =
            crate::backend::appimage_elf::tests::build_test_elf64_le(&[(".upd_info", b"\0\0\0\0")]);
        std::fs::write(&path, empty).unwrap();
        assert_eq!(
            update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
            "github:me/app@latest:App-*.AppImage"
        );
        assert_eq!(update_source_for(&path, ""), "");
        std::fs::write(&path, b"no ELF here").unwrap();
        assert_eq!(
            update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
            "github:me/app@latest:App-*.AppImage"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_download_keeps_embedded_info_only_on_the_same_release_stream() {
        let path = std::env::temp_dir().join(format!(
            "caerus-appimage-stream-{}.AppImage",
            std::process::id()
        ));
        let with_info = |info: &[u8]| {
            let elf =
                crate::backend::appimage_elf::tests::build_test_elf64_le(&[(".upd_info", info)]);
            std::fs::write(&path, elf).unwrap();
        };
        let fallback = "github:me/app@latest:App-*.AppImage";
        let asset = "App-2.0-x86_64.AppImage";
        let release = [asset, "App-2.0-aarch64.AppImage"];
        let keep = |path: &Path| {
            update_source_for_download(path, fallback, asset, &release, "v2.0", "x86_64")
        };
        // Same repository and tag, a pattern matching the download: kept.
        with_info(b"gh-releases-zsync|Me|App|latest|App-*-x86_64.AppImage.zsync\0");
        assert_eq!(keep(&path), "github:Me/App@latest:App-*-x86_64.AppImage");
        // A pinned older tag would offer v1.0 as an update to v2.0.
        with_info(b"gh-releases-zsync|me|app|v1.0|App-*.AppImage.zsync\0");
        assert_eq!(keep(&path), fallback);
        // Another repository, a pattern missing the download, or zsync.
        with_info(b"gh-releases-zsync|other|app|latest|App-*.AppImage.zsync\0");
        assert_eq!(keep(&path), fallback);
        with_info(b"gh-releases-zsync|me|app|latest|App-*-aarch64.AppImage.zsync\0");
        assert_eq!(keep(&path), fallback);
        with_info(b"zsync|https://example.com/App.AppImage.zsync\0");
        assert_eq!(keep(&path), fallback);
        // A generic pattern that also picks a sibling product's file.
        with_info(b"gh-releases-zsync|me|app|latest|*-x86_64.AppImage.zsync\0");
        let shared = [asset, "Other-2.0-x86_64.AppImage"];
        assert_eq!(
            update_source_for_download(&path, fallback, asset, &shared, "v2.0", "x86_64"),
            fallback
        );
        // The same generic pattern is kept when only this asset matches it.
        assert_eq!(keep(&path), "github:me/app@latest:*-x86_64.AppImage");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn static_only_add_refuses_a_runtime_only_file() {
        let env = TestEnv::new("static-only");
        let path = env.source_dir().join("runtime.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);
        assert!(integrate_with_consent(&path, false).is_err());
        assert!(path.exists());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn integrating_a_relative_symlink_installs_a_copy_of_its_target() {
        let env = TestEnv::new("symlink");
        let real = env.source_dir().join("Real.AppImage");
        write_fixture_appimage(&real, DESKTOP_WITHOUT_ICON);
        let link = env.source_dir().join("Link.AppImage");
        std::os::unix::fs::symlink("Real.AppImage", &link).unwrap();
        let installed = integrate(&link).unwrap();
        let meta = installed.appimage_path.symlink_metadata().unwrap();
        assert!(
            meta.is_file(),
            "the installed AppImage must be a real file, not a link that dangles in ~/Applications"
        );
        assert!(real.is_file(), "the link's target is left where it is");
        assert!(link.is_file(), "the link still resolves");
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn an_already_integrated_appimage_is_refused_not_moved() {
        let env = TestEnv::new("reintegrate");
        let source = env.source_dir().join("App.AppImage");
        write_fixture_appimage(&source, DESKTOP_WITHOUT_ICON);
        let installed = integrate(&source).unwrap();
        let link = env.source_dir().join("Shortcut.AppImage");
        std::os::unix::fs::symlink(&installed.appimage_path, &link).unwrap();

        for again in [&installed.appimage_path, &link] {
            let error = integrate(again).unwrap_err();
            assert!(error.contains("already integrated"), "{error}");
        }
        assert!(installed.appimage_path.is_file());
        assert_eq!(list_integrated().len(), 1);
    }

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
    fn list_integrated_keeps_entries_whose_appimage_is_gone() {
        let env = TestEnv::new("stale");
        std::fs::create_dir_all(applications_dir()).unwrap();
        std::fs::write(
            applications_dir().join("stale.desktop"),
            "[Desktop Entry]\nType=Application\nName=Gone\nX-Caerus-AppImagePath=/does/not/exist.AppImage\nX-Caerus-UpdateSource=\nX-Caerus-Version=\n",
        )
        .unwrap();

        let listed = list_integrated();
        assert_eq!(listed.len(), 1, "a leftover launcher must stay removable");
        assert!(!listed[0].appimage_path.exists());
        remove(&listed[0]).unwrap();
        assert!(list_integrated().is_empty());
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
        write_script(
            &path,
            "mkdir -p squashfs-root\nprintf '[Desktop Entry]\nName=Fixture\nIcon=icon.xpm\nExec=AppRun\n' > squashfs-root/app.desktop\nprintf XPM > squashfs-root/icon.xpm",
        );

        let app = integrate(&path).unwrap();
        let icon = app.icon_path.as_ref().unwrap();
        assert_eq!(extension_of(icon), "xpm");
        assert_eq!(list_integrated(), std::slice::from_ref(&app));
        remove(&app).unwrap();
        assert!(!icon.exists());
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

        if crate::backend::proc_ids::uids().is_some_and(|(_, effective)| effective == 0) {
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

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn replacing_keeps_the_installed_path_whatever_the_new_suffix() {
        let env = TestEnv::new("suffix");
        let path = env.source_dir().join("App.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate(&path).unwrap();

        let release = env.source_dir().join("release/app.appimage");
        write_fixture_appimage(&release, DESKTOP_WITH_ICON);
        let updated = replace(&app, &release, "v2", "", true).unwrap();
        assert_eq!(updated.appimage_path, app.appimage_path);
        assert!(updated.appimage_path.exists());
        let installed: Vec<_> = std::fs::read_dir(home_applications_dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(installed.len(), 1, "{installed:?}");
    }

    #[test]
    fn staging_files_never_follow_or_replace_an_existing_path() {
        let dir = std::env::temp_dir().join(format!("caerus-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "precious").unwrap();
        let planted = dir.join("app.desktop.tmp");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        assert!(write_new_file(&planted, "clobbered", None).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(planted.symlink_metadata().unwrap().file_type().is_symlink());
        let fresh = dir.join("fresh");
        write_new_file(&fresh, "x", None).unwrap();
        assert!(write_new_file(&fresh, "y", None).is_err());
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "x");
        assert_ne!(operation_tag(), operation_tag());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn exec_lines(app: &AppImageApp) -> Vec<String> {
        std::fs::read_to_string(&app.desktop_path)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("Exec="))
            .map(String::from)
            .collect()
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn launch_options_are_saved_reloaded_and_survive_replace() {
        let env = TestEnv::new("launch-options");
        let path = env.source_dir().join("App.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate(&path).unwrap();
        assert_eq!(app.launch, LaunchOptions::default());
        assert!(!std::fs::read_to_string(&app.desktop_path)
            .unwrap()
            .contains("X-Caerus-Launch"));

        let options = LaunchOptions {
            args: "--ozone-platform=wayland \"two words\"".into(),
            env: vec![
                ("GDK_BACKEND".into(), "x11".into()),
                ("V".into(), "a b;c%".into()),
            ],
        };
        let saved = set_launch_options(&app, &options).unwrap();
        assert_eq!(saved.launch, options);
        assert_eq!(exec_lines(&saved).len(), 1);
        assert!(exec_lines(&saved)[0].starts_with("Exec=env \"GDK_BACKEND=x11\" \"V=a b;c%%\" \""));
        assert!(exec_lines(&saved)[0].ends_with(" \"--ozone-platform=wayland\" \"two words\" %U"));
        // A fresh read of the file gives the same app.
        assert_eq!(list_integrated(), vec![saved.clone()]);
        // The stale copy is refused.
        assert!(set_launch_options(&app, &LaunchOptions::default()).is_err());

        let release = env.source_dir().join("release/app.AppImage");
        write_fixture_appimage(&release, DESKTOP_WITH_ICON);
        let updated = replace(&saved, &release, "v2", "", true).unwrap();
        assert_eq!(updated.launch, options);
        assert_eq!(exec_lines(&updated), exec_lines(&saved));
        assert_eq!(list_integrated(), vec![updated.clone()]);

        let cleared = set_launch_options(&updated, &LaunchOptions::default()).unwrap();
        assert_eq!(cleared.launch, LaunchOptions::default());
        assert_eq!(exec_lines(&cleared).len(), 1);
        assert!(exec_lines(&cleared)[0].ends_with(" %U"));
        assert!(!exec_lines(&cleared)[0].contains("env"));
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn invalid_launch_options_change_nothing() {
        let env = TestEnv::new("launch-invalid");
        let path = env.source_dir().join("App.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate(&path).unwrap();
        let before = std::fs::read_to_string(&app.desktop_path).unwrap();
        for bad in [
            LaunchOptions {
                args: "a\nb".into(),
                env: vec![],
            },
            LaunchOptions {
                args: String::new(),
                env: vec![("1X".into(), "v".into())],
            },
            LaunchOptions {
                args: String::new(),
                env: vec![("X".into(), "v\r".into())],
            },
        ] {
            assert!(set_launch_options(&app, &bad).is_err());
        }
        assert_eq!(std::fs::read_to_string(&app.desktop_path).unwrap(), before);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn an_icon_that_cannot_be_put_in_place_is_not_named_by_the_entry() {
        let env = TestEnv::new("icon-blocked");
        let path = env.source_dir().join("Blocked.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        // A non-empty directory where the icon goes: renaming onto it fails.
        let blocker = icons_dir().join("blocked-appimage.png");
        std::fs::create_dir_all(blocker.join("x")).unwrap();

        let app = integrate(&path).unwrap();
        assert_eq!(app.icon_path, None);
        let entry = std::fs::read_to_string(&app.desktop_path).unwrap();
        assert!(!entry.contains("Icon="), "{entry}");
        let leftovers: Vec<_> = std::fs::read_dir(icons_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn a_nonregular_desktop_entry_refuses_replacement() {
        let env = TestEnv::new("rollback");
        let path = env.source_dir().join("Roll.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate(&path).unwrap();
        let old_binary = std::fs::read(&app.appimage_path).unwrap();
        let old_icon = std::fs::read(app.icon_path.as_ref().unwrap()).unwrap();

        // Swap the entry for a non-empty directory before replacement.
        std::fs::remove_file(&app.desktop_path).unwrap();
        std::fs::create_dir_all(app.desktop_path.join("x")).unwrap();

        let release = env.source_dir().join("release/Roll.AppImage");
        write_fixture_appimage(&release, DESKTOP_WITH_ICON);
        std::fs::write(
            &release,
            std::fs::read_to_string(&release)
                .unwrap()
                .replace("PNGFAKE", "PNGNEW"),
        )
        .unwrap();
        let error = replace(&app, &release, "v2", "", true).unwrap_err();
        assert!(error.contains("desktop entry"), "{error}");
        assert!(!error.contains("rollback also failed"), "{error}");
        assert_eq!(std::fs::read(&app.appimage_path).unwrap(), old_binary);
        assert_eq!(
            std::fs::read(app.icon_path.as_ref().unwrap()).unwrap(),
            old_icon
        );
        let stray: Vec<_> = std::fs::read_dir(home_applications_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(stray.is_empty(), "{stray:?}");
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn a_stale_update_cannot_recreate_a_missing_appimage() {
        let env = TestEnv::new("rollback-missing");
        let path = env.source_dir().join("Gone.AppImage");
        write_fixture_appimage(&path, DESKTOP_WITH_ICON);
        let app = integrate(&path).unwrap();
        std::fs::remove_file(&app.appimage_path).unwrap();
        std::fs::remove_file(&app.desktop_path).unwrap();
        std::fs::create_dir_all(app.desktop_path.join("x")).unwrap();

        let release = env.source_dir().join("release/Gone.AppImage");
        write_fixture_appimage(&release, DESKTOP_WITH_ICON);
        assert!(replace(&app, &release, "v2", "", true).is_err());
        assert!(
            !app.appimage_path.exists(),
            "the update must not publish a binary the failed entry does not list"
        );
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn remove_refuses_to_trash_symlinks_or_similarly_named_files() {
        let env = TestEnv::new("remove-exact-filename");
        for (case, part) in [("symlink", ""), ("extra-suffix", ".other")] {
            let path = env.source_dir().join(format!("{case}.AppImage"));
            write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);
            let app = integrate(&path).unwrap();
            let kept = env.source_dir().join(format!("{case}-keep.AppImage"));
            std::fs::rename(&app.appimage_path, &kept).unwrap();
            if part.is_empty() {
                std::os::unix::fs::symlink(&kept, &app.appimage_path).unwrap();
            } else {
                let other = app.appimage_path.with_extension("other.AppImage");
                std::fs::copy(&kept, &other).unwrap();
                let desktop = std::fs::read_to_string(&app.desktop_path).unwrap();
                std::fs::write(
                    &app.desktop_path,
                    desktop.replace(
                        &format!("X-Caerus-AppImagePath={}", app.appimage_path.display()),
                        &format!("X-Caerus-AppImagePath={}", other.display()),
                    ),
                )
                .unwrap();
            }
            let edited = list_integrated().remove(0);
            assert!(!is_managed_binary(&edited));
            remove(&edited).unwrap();
            assert!(edited.appimage_path.exists());
            assert!(kept.exists());
            assert!(!edited.desktop_path.exists());
        }
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn a_root_desktop_entry_symlinked_into_usr_is_followed() {
        let env = TestEnv::new("desktop-link");
        let path = env.source_dir().join("Linked.AppImage");
        write_script(
            &path,
            &format!(
                "[ \"$1\" = --appimage-extract ] || exit 1\n\
                 mkdir -p squashfs-root/usr/share/applications\n\
                 case \"$2\" in\n\
                   '*.desktop') ln -sf usr/share/applications/app.desktop squashfs-root/app.desktop ;;\n\
                   usr/share/applications/app.desktop) printf '{DESKTOP_WITHOUT_ICON}' > squashfs-root/usr/share/applications/app.desktop ;;\n\
                   *) exit 2 ;;\n\
                 esac\n"
            ),
        );
        let app = integrate(&path).unwrap();
        assert_eq!(app.name, "Fixture App");
    }
}
