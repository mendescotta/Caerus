// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading what is needed from an AppImage: its desktop entry and its icon.
use super::extractor::{exec_capable_runner_dir, static_offset, Extractor};
use super::scratch::{unique_scratch_dir, ScratchGuard};
use crate::backend::appimage_desktop::parse_desktop_entry;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_ENTRY: u64 = 1024 * 1024;

pub(super) const ICON_EXTENSIONS: [&str; 3] = ["png", "svg", "xpm"];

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
    // The image decides how large this is; a real entry is a few kilobytes.
    let mut contents = String::new();
    let file = std::fs::File::open(real).ok()?;
    let read = file
        .take(MAX_ENTRY + 1)
        .read_to_string(&mut contents)
        .ok()?;
    (read as u64 <= MAX_ENTRY).then_some(contents)
}

/// An AppImage whose desktop entry and icon were extracted and checked,
/// before anything is installed. Holds the scratch directory open.
pub(super) struct Extracted {
    pub(super) entry: crate::backend::appimage_desktop::DesktopEntry,
    pub(super) icon: Option<(PathBuf, String)>,
    pub(super) _scratch: ScratchGuard,
    /// A second private directory when the scratch one is on a `noexec` mount.
    pub(super) _runner_scratch: Option<ScratchGuard>,
}

/// Extracts only `source_path`'s root desktop entry and its icon (never
/// the whole image). Fails, touching nothing, if the file can't be
/// extracted or carries no desktop entry.
pub(super) fn extract(source_path: &Path, allow_runtime: bool) -> Result<Extracted, String> {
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
