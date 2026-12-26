//! Configuration files the package manager left next to ones the user
//! modified: XBPS writes `<path>.new-<version>_<revision>` and keeps the
//! user's file, APK writes `<path>.apk-new`. This module finds them and
//! diffs them against the current file, all unprivileged and read-only;
//! accepting or discarding goes through the helper (`CONFNEW_*`).
use caerus_core::backend::Backend;
use caerus_core::pending::{self, Identity, Name};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The naming scheme of the backend this build drives.
pub const BACKEND: Backend = if cfg!(feature = "apk") {
    Backend::Apk
} else {
    Backend::Xbps
};

/// Directories below `/etc` that are searched (`/etc/a/b/c/d/x` is depth 4).
const MAX_DEPTH: usize = 6;
/// Directory entries examined in one scan.
const MAX_ENTRIES: usize = 200_000;
/// Pending files reported.
const MAX_RESULTS: usize = 1000;
/// Largest file read for a diff.
const MAX_DIFF_BYTES: u64 = 1024 * 1024;
/// Largest `lines(old) * lines(new)` the exact comparison will handle.
const MAX_LCS_CELLS: usize = 4_000_000;
const CONTEXT: usize = 3;

/// A file's state as seen by the current user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub readable: bool,
}

/// What is at the base path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseState {
    Missing,
    /// A regular file (which the user may or may not be able to read).
    Regular(FileInfo),
    /// Something Caerus will not replace: a symlink, directory, ... The text
    /// says what it is.
    Unsupported(String),
}

/// A directory on the way to a pending file, as the scan saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirId {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl DirId {
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).ok()?;
        meta.file_type().is_dir().then(|| Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// Still the same real directory, not a link someone swapped in.
    fn intact(&self) -> bool {
        Self::of(&self.path).is_some_and(|now| now == *self)
    }
}

fn chain_intact(chain: &[DirId]) -> bool {
    chain.iter().all(DirId::intact)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingConfig {
    /// Every directory from `/etc` down to the file's directory.
    pub parents: Vec<DirId>,
    /// The file the package manager kept for the user (may not exist).
    pub base: PathBuf,
    pub base_state: BaseState,
    /// The new file shipped by the package.
    pub new_path: PathBuf,
    pub new_info: FileInfo,
    /// What the scan saw of the new file and of a regular base; sent to the
    /// helper so it refuses files replaced after the review.
    pub new_identity: Identity,
    pub base_identity: Option<Identity>,
    /// XBPS `<version>_<revision>`; always `None` for APK.
    pub version: Option<String>,
}

/// Opens `path` for reading without following a final symlink and without
/// blocking on a FIFO or device, and returns it only if the opened
/// descriptor is a regular file.
fn open_regular(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, meta))
}

fn info_of(path: &Path, meta: &fs::Metadata) -> FileInfo {
    FileInfo {
        size: meta.len(),
        modified: meta.modified().ok(),
        readable: open_regular(path).is_ok(),
    }
}

fn describe_kind(kind: fs::FileType) -> &'static str {
    if kind.is_symlink() {
        "a symbolic link"
    } else if kind.is_dir() {
        "a directory"
    } else {
        "not a regular file"
    }
}

fn identify(meta: &fs::Metadata) -> Identity {
    let time = |seconds, ns| i128::from(seconds) * 1_000_000_000 + i128::from(ns);
    Identity {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.size(),
        modified_ns: time(meta.mtime(), meta.mtime_nsec()),
        changed_ns: time(meta.ctime(), meta.ctime_nsec()),
    }
}

/// Classifies the base path without following links.
fn base_state_of(base: &Path) -> (BaseState, Option<Identity>) {
    match fs::symlink_metadata(base) {
        Ok(meta) if meta.file_type().is_file() => (
            BaseState::Regular(info_of(base, &meta)),
            Some(identify(&meta)),
        ),
        Ok(meta) => (
            BaseState::Unsupported(describe_kind(meta.file_type()).to_string()),
            None,
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (BaseState::Missing, None),
        Err(e) => (
            BaseState::Unsupported(format!("cannot be examined: {e}")),
            None,
        ),
    }
}

/// Searches `<root>/etc` for pending files (`root` is `/` outside tests).
/// Symbolic links are neither followed nor reported, unreadable directories
/// below `etc` are skipped, and the search is bounded in depth and size. An
/// `etc` that cannot be listed is an error, not an empty result.
pub fn try_scan(root: &Path, backend: Backend) -> Result<Vec<PendingConfig>, String> {
    let etc = root.join("etc");
    scan_listing(root, backend).map_err(|e| format!("Cannot read {}: {e}", etc.display()))
}

/// [`try_scan`] without the root check: an unreadable `etc` yields nothing.
#[cfg(test)]
pub fn scan(root: &Path, backend: Backend) -> Vec<PendingConfig> {
    scan_listing(root, backend).unwrap_or_default()
}

/// The scan itself. The only error is the listing of `<root>/etc` that the
/// scan actually uses (a single open, so there is no second attempt whose
/// failure could be mistaken for "nothing pending"); child directories
/// that cannot be listed are skipped.
fn scan_listing(root: &Path, backend: Backend) -> io::Result<Vec<PendingConfig>> {
    let mut found = Vec::new();
    let mut budget = MAX_ENTRIES;
    let mut chain = Vec::new();
    walk(
        &root.join("etc"),
        backend,
        1,
        &mut budget,
        &mut found,
        &mut chain,
    )?;
    found.sort_by(|a, b| a.new_path.cmp(&b.new_path));
    Ok(found)
}

pub fn scan_system() -> Result<Vec<PendingConfig>, String> {
    try_scan(Path::new("/"), BACKEND)
}

fn walk(
    dir: &Path,
    backend: Backend,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<PendingConfig>,
    chain: &mut Vec<DirId>,
) -> io::Result<()> {
    // `dir` must itself be a real directory, not a symlink to one.
    let Some(id) = DirId::of(dir) else {
        // Not a real directory: nothing to scan, but a directory that
        // cannot be listed at all is reported.
        return fs::read_dir(dir).map(drop);
    };
    chain.push(id);
    let result = walk_entries(dir, backend, depth, budget, found, chain);
    chain.pop();
    result
}

fn walk_entries(
    dir: &Path,
    backend: Backend,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<PendingConfig>,
    chain: &mut Vec<DirId>,
) -> io::Result<()> {
    let entries = fs::read_dir(dir)?;
    // The directory that was opened is the one that was checked.
    if !chain_intact(chain) {
        return Ok(());
    }
    for entry in entries.flatten() {
        if *budget == 0 || found.len() >= MAX_RESULTS {
            return Ok(());
        }
        *budget -= 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if depth < MAX_DEPTH && chain_intact(chain) {
                // A child directory that cannot be listed is skipped.
                let _ = walk(&path, backend, depth + 1, budget, found, chain);
            }
        } else if kind.is_file() {
            let name = entry.file_name();
            let Some(pending) = name.to_str().and_then(|name| Name::parse(name, backend)) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let base = path.with_file_name(pending.base);
            let (base_state, base_identity) = base_state_of(&base);
            found.push(PendingConfig {
                parents: chain.clone(),
                base,
                base_state,
                base_identity,
                new_identity: identify(&meta),
                new_info: info_of(&path, &meta),
                version: pending.version.map(str::to_owned),
                new_path: path,
            });
        }
    }
    Ok(())
}

impl PendingConfig {
    /// The absolute path in the form the helper accepts, if it does.
    pub fn helper_path(&self) -> Option<&str> {
        let path = self.new_path.to_str()?;
        pending::base_path(path, BACKEND).ok()?;
        Some(path)
    }

    /// The current file's details, if it is a regular file.
    #[cfg(test)]
    fn base_info(&self) -> Option<&FileInfo> {
        match &self.base_state {
            BaseState::Regular(info) => Some(info),
            _ => None,
        }
    }

    /// Whether the helper can act on this entry (accepting needs a missing
    /// or regular base; a symlink or directory is never replaced).
    pub fn actionable(&self) -> bool {
        self.helper_path().is_some() && !matches!(self.base_state, BaseState::Unsupported(_))
    }
}

/// What comparing a pending file with the current one produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diff {
    Identical,
    /// Unified diff text, one logical line per `\n`.
    Text(String),
    Binary,
    TooLarge,
    /// A file could not be read; the string is the message to show.
    Unreadable(String),
    /// The base is a symlink or another unsupported kind of file.
    Unsupported(String),
    /// A file was replaced after the scan; the list must be refreshed.
    Changed,
}

impl Diff {
    /// The message shown in place of a diff, if there is no diff to show.
    pub fn notice(&self) -> Option<&str> {
        match self {
            Self::Identical => Some("The files are identical."),
            Self::Binary => Some("binary file differs"),
            Self::TooLarge => Some("The files are too large to compare here."),
            Self::Unreadable(message) | Self::Unsupported(message) => Some(message),
            Self::Changed => {
                Some("The file changed since it was listed. Refresh to review it again.")
            }
            Self::Text(_) => None,
        }
    }
}

enum Loaded {
    Bytes(Vec<u8>),
    TooLarge,
    Unreadable(String),
}

fn describe_open_error(path: &Path, e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::PermissionDenied {
        format!("cannot read {} as your user", path.display())
    } else if e.raw_os_error() == Some(libc::ELOOP) {
        format!("{} is a symbolic link", path.display())
    } else {
        format!("cannot read {}: {e}", path.display())
    }
}

/// Reads an opened regular file, up to the diff limit.
fn read_limited(path: &Path, file: fs::File) -> Loaded {
    let mut bytes = Vec::new();
    match file.take(MAX_DIFF_BYTES + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() as u64 > MAX_DIFF_BYTES => Loaded::TooLarge,
        Ok(_) => Loaded::Bytes(bytes),
        Err(e) => Loaded::Unreadable(describe_open_error(path, &e)),
    }
}

/// Opens, checks against what the scan saw, and reads one file.
fn load(path: &Path, expected: &Identity) -> Result<Vec<u8>, Diff> {
    let (file, meta) =
        open_regular(path).map_err(|e| Diff::Unreadable(describe_open_error(path, &e)))?;
    if identify(&meta) != *expected {
        return Err(Diff::Changed);
    }
    match read_limited(path, file) {
        Loaded::Bytes(bytes) => Ok(bytes),
        Loaded::TooLarge => Err(Diff::TooLarge),
        Loaded::Unreadable(message) => Err(Diff::Unreadable(message)),
    }
}

/// Compares the base with the pending file. A missing base diffs against an
/// empty file, so the whole new file shows as added. Files are opened without
/// following symlinks or blocking, and must still be the ones that were
/// listed.
pub fn diff_pending(pending: &PendingConfig) -> Diff {
    // A parent directory swapped for a symlink would redirect every open.
    if !chain_intact(&pending.parents) {
        return Diff::Changed;
    }
    let old = match (&pending.base_state, &pending.base_identity) {
        (BaseState::Unsupported(what), _) => {
            return Diff::Unsupported(format!(
                "{} is {what}; Caerus only replaces regular files, so nothing can be done here.",
                pending.base.display()
            ));
        }
        (BaseState::Regular(_), Some(identity)) => match load(&pending.base, identity) {
            Ok(bytes) => bytes,
            Err(diff) => return diff,
        },
        (BaseState::Regular(_), None) => return Diff::Changed,
        (BaseState::Missing, _) => {
            // It must still be missing, or the helper would refuse.
            if fs::symlink_metadata(&pending.base).is_ok() {
                return Diff::Changed;
            }
            Vec::new()
        }
    };
    let new = match load(&pending.new_path, &pending.new_identity) {
        Ok(bytes) => bytes,
        Err(diff) => return diff,
    };
    diff_bytes(&old, &new, &pending.base, &pending.new_path)
}

fn diff_bytes(old: &[u8], new: &[u8], old_path: &Path, new_path: &Path) -> Diff {
    if old == new {
        return Diff::Identical;
    }
    let (Some(old), Some(new)) = (text_of(old), text_of(new)) else {
        return Diff::Binary;
    };
    let text = unified_diff(
        &old_path.display().to_string(),
        &new_path.display().to_string(),
        old,
        new,
    );
    Diff::Text(text)
}

/// Text only: no NUL byte and valid UTF-8.
fn text_of(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Equal,
    Delete,
    Insert,
}

/// A line-based edit script from `old` to `new`: common prefix and suffix are
/// trimmed, the middle is solved by an LCS table (or, if that would be too
/// large, replaced wholesale).
fn edit_script(old: &[&str], new: &[&str]) -> Vec<Kind> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    );
    let mut script = vec![Kind::Equal; prefix];
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 || (n + 1).saturating_mul(m + 1) > MAX_LCS_CELLS {
        script.extend(std::iter::repeat_n(Kind::Delete, n));
        script.extend(std::iter::repeat_n(Kind::Insert, m));
    } else {
        // lcs[i][j]: length of the LCS of a[i..] and b[j..].
        let width = m + 1;
        let mut lcs = vec![0u32; (n + 1) * width];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * width + j] = if a[i] == b[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && a[i] == b[j] {
                script.push(Kind::Equal);
                i += 1;
                j += 1;
            } else if i < n && (j == m || lcs[(i + 1) * width + j] >= lcs[i * width + j + 1]) {
                script.push(Kind::Delete);
                i += 1;
            } else {
                script.push(Kind::Insert);
                j += 1;
            }
        }
    }
    script.extend(std::iter::repeat_n(Kind::Equal, suffix));
    script
}

/// Splits keeping each line's terminator, so a missing final newline counts
/// as a difference.
fn lines_of(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn range_header(start_before: usize, len: usize) -> String {
    match len {
        0 => format!("{start_before},0"),
        1 => format!("{}", start_before + 1),
        _ => format!("{},{len}", start_before + 1),
    }
}

/// A unified diff (3 lines of context) of `old` to `new`; empty when equal.
pub fn unified_diff(old_name: &str, new_name: &str, old: &str, new: &str) -> String {
    let (a, b) = (lines_of(old), lines_of(new));
    let script = edit_script(&a, &b);
    let changes: Vec<usize> = (0..script.len())
        .filter(|&i| script[i] != Kind::Equal)
        .collect();
    if changes.is_empty() {
        return String::new();
    }
    // Lines of each side consumed before every operation.
    let mut before = Vec::with_capacity(script.len() + 1);
    let (mut x, mut y) = (0, 0);
    for kind in &script {
        before.push((x, y));
        match kind {
            Kind::Equal => {
                x += 1;
                y += 1;
            }
            Kind::Delete => x += 1,
            Kind::Insert => y += 1,
        }
    }
    before.push((x, y));

    let mut out = format!("--- {old_name}\n+++ {new_name}\n");
    let mut i = 0;
    while i < changes.len() {
        let mut j = i;
        while j + 1 < changes.len() && changes[j + 1] - changes[j] <= 2 * CONTEXT + 1 {
            j += 1;
        }
        let start = changes[i].saturating_sub(CONTEXT);
        let end = (changes[j] + 1 + CONTEXT).min(script.len());
        let (a_start, b_start) = before[start];
        let (a_end, b_end) = before[end];
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range_header(a_start, a_end - a_start),
            range_header(b_start, b_end - b_start)
        ));
        for k in start..end {
            let (sign, line) = match script[k] {
                Kind::Equal => (' ', a[before[k].0]),
                Kind::Delete => ('-', a[before[k].0]),
                Kind::Insert => ('+', b[before[k].1]),
            };
            out.push(sign);
            out.push_str(line.strip_suffix('\n').unwrap_or(line));
            out.push('\n');
            if !line.ends_with('\n') {
                out.push_str("\\ No newline at end of file\n");
            }
        }
        i = j + 1;
    }
    out
}

/// How a line of a unified diff is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Header,
    Hunk,
    Added,
    Removed,
    Context,
}

pub fn classify_line(line: &str) -> LineKind {
    if line.starts_with("+++ ") || line.starts_with("--- ") {
        LineKind::Header
    } else if line.starts_with("@@") {
        LineKind::Hunk
    } else if line.starts_with('+') {
        LineKind::Added
    } else if line.starts_with('-') {
        LineKind::Removed
    } else {
        LineKind::Context
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "caerus-pending-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            fs::create_dir_all(root.join("etc")).unwrap();
            Self(root)
        }
        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_etc_that_cannot_be_listed_is_an_error_not_an_empty_result() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let _ = fs::remove_dir_all(fx.0.join("etc"));
        let err = try_scan(&fx.0, Backend::Xbps).unwrap_err();
        assert!(err.contains("Cannot read"), "{err}");
        fx.write("etc/hosts", b"a\n");
        assert_eq!(try_scan(&fx.0, Backend::Xbps).unwrap().len(), 0);
        // Listing denied (not meaningful for root, which ignores modes).
        fs::set_permissions(fx.0.join("etc"), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(fx.0.join("etc")).is_err() {
            assert!(try_scan(&fx.0, Backend::Xbps).is_err());
        }
        fs::set_permissions(fx.0.join("etc"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_root_listing_error_is_propagated_and_child_errors_are_skipped() {
        let fx = Fixture::new();
        // The one listing the scan uses fails: the error comes from it.
        let (mut found, mut budget, mut chain) = (Vec::new(), MAX_ENTRIES, Vec::new());
        let missing = fx.0.join("etc/missing");
        let err = walk_entries(
            &missing,
            Backend::Xbps,
            1,
            &mut budget,
            &mut found,
            &mut chain,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        // An unlistable child directory is skipped; siblings still found.
        fx.write("etc/a.conf.new-1.0_1", b"x\n");
        fs::create_dir_all(fx.0.join("etc/locked")).unwrap();
        fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let result = try_scan(&fx.0, Backend::Xbps);
        fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.unwrap().len(), 1);
    }

    #[test]
    fn xbps_scan_reports_pending_files_with_and_without_a_base() {
        let fx = Fixture::new();
        fx.write("etc/hosts", b"a\n");
        fx.write("etc/hosts.new-0.146_4", b"b\n");
        fx.write("etc/ssh/sshd_config.new-9.8_1", b"c\n");
        fx.write("etc/not-pending.new-latest", b"x");
        fx.write("etc/other.apk-new", b"x");
        let found = scan(&fx.0, Backend::Xbps);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].base, fx.0.join("etc/hosts"));
        assert_eq!(found[0].version.as_deref(), Some("0.146_4"));
        assert_eq!(found[0].new_info.size, 2);
        assert!(found[0].new_info.readable);
        assert!(found[0].base_info().is_some_and(|i| i.size == 2));
        assert_eq!(found[1].base, fx.0.join("etc/ssh/sshd_config"));
        assert_eq!(found[1].base_state, BaseState::Missing);
        assert!(found[1].base_identity.is_none());
    }

    #[test]
    fn apk_scan_uses_the_apk_suffix() {
        let fx = Fixture::new();
        fx.write("etc/fstab", b"a\n");
        fx.write("etc/fstab.apk-new", b"b\n");
        fx.write("etc/hosts.new-1_1", b"x");
        let found = scan(&fx.0, Backend::Apk);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].version, None);
    }

    #[test]
    fn scan_skips_symlinks_unreadable_directories_and_deep_trees() {
        let fx = Fixture::new();
        let real = fx.write("outside/real.conf.new-1_1", b"x");
        std::os::unix::fs::symlink(&real, fx.0.join("etc/link.new-1_1")).unwrap();
        std::os::unix::fs::symlink(fx.0.join("outside"), fx.0.join("etc/linkdir")).unwrap();
        fx.write("etc/locked/a.new-1_1", b"x");
        fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        fx.write("etc/1/2/3/4/5/6/deep.new-1_1", b"x");
        let found = scan(&fx.0, Backend::Xbps);
        fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        // Running as root would read the locked directory, which is fine too.
        assert!(found.iter().all(|p| !p.new_path.ends_with("link.new-1_1")));
        assert!(found.iter().all(|p| !p.new_path.ends_with("deep.new-1_1")));
        assert!(found
            .iter()
            .all(|p| !p.new_path.starts_with(fx.0.join("etc/linkdir"))));
    }

    #[test]
    fn unreadable_files_report_a_message_instead_of_failing() {
        let fx = Fixture::new();
        let base = fx.write("etc/shadow", b"a\n");
        let new = fx.write("etc/shadow.new-1_1", b"b\n");
        fs::set_permissions(&new, fs::Permissions::from_mode(0o000)).unwrap();
        let found = scan(&fx.0, Backend::Xbps);
        assert_eq!(found[0].base, base);
        if fs::File::open(&new).is_ok() {
            return; // root ignores modes
        }
        assert!(!found[0].new_info.readable);
        match diff_pending(&found[0]) {
            Diff::Unreadable(message) => assert!(message.contains("cannot read"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert!(diff_pending(&found[0])
            .notice()
            .is_some_and(|m| m.contains("as your user")));
    }

    #[test]
    fn diff_pending_handles_text_binary_identical_and_missing_base() {
        let fx = Fixture::new();
        fx.write("etc/a", b"one\ntwo\n");
        fx.write("etc/a.new-1_1", b"one\n2\n");
        fx.write("etc/b", b"\0\x01");
        fx.write("etc/b.new-1_1", b"\0\x02");
        fx.write("etc/c", b"same\n");
        fx.write("etc/c.new-1_1", b"same\n");
        fx.write("etc/d.new-1_1", b"fresh\n");
        let found = scan(&fx.0, Backend::Xbps);
        assert!(matches!(diff_pending(&found[0]), Diff::Text(t) if t.contains("-two\n+2\n")));
        assert_eq!(diff_pending(&found[1]), Diff::Binary);
        assert_eq!(diff_pending(&found[2]), Diff::Identical);
        assert!(matches!(diff_pending(&found[3]),
            Diff::Text(t) if t.contains("@@ -0,0 +1 @@\n+fresh\n")));
    }

    #[test]
    fn a_symlinked_or_special_base_is_reported_as_unsupported() {
        let fx = Fixture::new();
        fx.write("etc/real", b"x\n");
        std::os::unix::fs::symlink("real", fx.0.join("etc/hosts")).unwrap();
        fx.write("etc/hosts.new-1_1", b"y\n");
        fs::create_dir(fx.0.join("etc/dir")).unwrap();
        fx.write("etc/dir.new-1_1", b"y\n");
        fx.write("etc/gone.new-1_1", b"y\n");
        let found = scan(&fx.0, Backend::Xbps);
        let by = |name: &str| found.iter().find(|p| p.new_path.ends_with(name)).unwrap();
        for name in ["hosts.new-1_1", "dir.new-1_1"] {
            let entry = by(name);
            assert!(
                matches!(entry.base_state, BaseState::Unsupported(_)),
                "{name}"
            );
            assert!(entry.base_identity.is_none());
            assert!(!entry.actionable());
            assert!(
                matches!(diff_pending(entry), Diff::Unsupported(_)),
                "{name}"
            );
        }
        assert!(matches!(&by("hosts.new-1_1").base_state,
            BaseState::Unsupported(what) if what.contains("symbolic link")));
        let missing = by("gone.new-1_1");
        assert_eq!(missing.base_state, BaseState::Missing);
    }

    #[test]
    fn an_unreadable_base_is_distinct_from_a_missing_one() {
        let fx = Fixture::new();
        let base = fx.write("etc/secret", b"x\n");
        fx.write("etc/secret.new-1_1", b"y\n");
        fs::set_permissions(&base, fs::Permissions::from_mode(0o000)).unwrap();
        let found = scan(&fx.0, Backend::Xbps);
        if fs::File::open(&base).is_ok() {
            return; // root ignores modes
        }
        assert!(matches!(&found[0].base_state, BaseState::Regular(i) if !i.readable));
        assert!(matches!(diff_pending(&found[0]),
            Diff::Unreadable(m) if m.contains("as your user")));
    }

    #[test]
    fn files_swapped_after_the_scan_are_not_followed_or_trusted() {
        let fx = Fixture::new();
        fx.write("etc/a", b"one\n");
        fx.write("etc/a.new-1_1", b"two\n");
        let found = scan(&fx.0, Backend::Xbps);
        let entry = &found[0];
        assert!(matches!(diff_pending(entry), Diff::Text(_)));

        // Replaced by a symlink to a secret.
        let secret = fx.write("secret", b"top secret\n");
        fs::remove_file(&entry.new_path).unwrap();
        std::os::unix::fs::symlink(&secret, &entry.new_path).unwrap();
        match diff_pending(entry) {
            Diff::Unreadable(m) => assert!(m.contains("symbolic link"), "{m}"),
            other => panic!("{other:?}"),
        }

        // Replaced by a FIFO: must neither block nor read.
        fs::remove_file(&entry.new_path).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&entry.new_path)
            .status();
        if made.is_ok_and(|s| s.success()) {
            assert!(matches!(diff_pending(entry), Diff::Unreadable(_)));
        }

        // Replaced by another regular file.
        let _ = fs::remove_file(&entry.new_path);
        fx.write("etc/a.new-1_1", b"different\n");
        assert_eq!(diff_pending(entry), Diff::Changed);
        // The base changed.
        fx.write("etc/a.new-1_1", b"two\n");
        let found = scan(&fx.0, Backend::Xbps);
        fx.write("etc/a", b"edited\n");
        assert_eq!(diff_pending(&found[0]), Diff::Changed);
        // A base that appeared after the scan.
        fx.write("etc/b.new-1_1", b"x\n");
        let found = scan(&fx.0, Backend::Xbps);
        fx.write("etc/b", b"appeared\n");
        let entry = found.iter().find(|p| p.base.ends_with("b")).unwrap();
        assert_eq!(diff_pending(entry), Diff::Changed);
    }

    #[test]
    fn a_parent_directory_swapped_for_a_symlink_is_not_followed() {
        let fx = Fixture::new();
        fx.write("etc/sub/a", b"one\n");
        fx.write("etc/sub/a.new-1_1", b"two\n");
        let found = scan(&fx.0, Backend::Xbps);
        assert_eq!(found.len(), 1);
        assert!(matches!(diff_pending(&found[0]), Diff::Text(_)));
        // Same names and contents elsewhere, reached through a symlink.
        fx.write("elsewhere/a", b"one\n");
        fx.write("elsewhere/a.new-1_1", b"two\n");
        fs::rename(fx.0.join("etc/sub"), fx.0.join("etc/sub.orig")).unwrap();
        std::os::unix::fs::symlink(fx.0.join("elsewhere"), fx.0.join("etc/sub")).unwrap();
        assert_eq!(diff_pending(&found[0]), Diff::Changed);
        // A fresh scan neither follows the link nor reports through it.
        assert!(scan(&fx.0, Backend::Xbps)
            .iter()
            .all(|p| !p.new_path.starts_with(fx.0.join("etc/sub/"))));
        // A directory replaced by another real directory is a different one.
        fs::remove_file(fx.0.join("etc/sub")).unwrap();
        fs::rename(fx.0.join("etc/sub.orig"), fx.0.join("etc/sub")).unwrap();
        assert!(matches!(diff_pending(&found[0]), Diff::Text(_)));
        fs::rename(fx.0.join("etc/sub"), fx.0.join("etc/moved")).unwrap();
        fx.write("etc/sub/a", b"one\n");
        fx.write("etc/sub/a.new-1_1", b"two\n");
        assert_eq!(diff_pending(&found[0]), Diff::Changed);
    }

    #[test]
    fn large_files_are_not_diffed() {
        let fx = Fixture::new();
        fx.write("etc/big", &vec![b'a'; MAX_DIFF_BYTES as usize + 1]);
        fx.write("etc/big.new-1_1", b"x\n");
        let found = scan(&fx.0, Backend::Xbps);
        assert_eq!(diff_pending(&found[0]), Diff::TooLarge);
    }

    #[test]
    fn diff_of_equal_text_is_empty() {
        assert_eq!(unified_diff("a", "b", "x\ny\n", "x\ny\n"), "");
    }

    #[test]
    fn diff_shows_changes_with_context() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n";
        assert_eq!(
            unified_diff("old", "new", old, new),
            "--- old\n+++ new\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n"
        );
    }

    #[test]
    fn distant_changes_make_separate_hunks() {
        let old: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let new = old.replacen("2\n", "two\n", 1).replacen("29\n", "x\n", 1);
        let diff = unified_diff("a", "b", &old, &new);
        assert_eq!(diff.matches("@@ -").count(), 2, "{diff}");
        assert!(diff.contains("@@ -1,5 +1,5 @@"));
        assert!(diff.contains("@@ -26,5 +26,5 @@"));
    }

    #[test]
    fn insertions_and_deletions_are_found() {
        assert_eq!(
            unified_diff("a", "b", "a\nc\n", "a\nb\nc\n"),
            "--- a\n+++ b\n@@ -1,2 +1,3 @@\n a\n+b\n c\n"
        );
        assert_eq!(
            unified_diff("a", "b", "a\nb\nc\n", "a\nc\n"),
            "--- a\n+++ b\n@@ -1,3 +1,2 @@\n a\n-b\n c\n"
        );
        assert_eq!(
            unified_diff("a", "b", "", "x\n"),
            "--- a\n+++ b\n@@ -0,0 +1 @@\n+x\n"
        );
    }

    #[test]
    fn a_missing_final_newline_is_a_difference() {
        assert_eq!(
            unified_diff("a", "b", "x\n", "x"),
            "--- a\n+++ b\n@@ -1 +1 @@\n-x\n+x\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn the_diff_picks_a_longest_common_subsequence() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "b\nc\nx\ne\nf\n";
        let diff = unified_diff("o", "n", old, new);
        let removed = diff
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"));
        let added = diff
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"));
        assert_eq!(removed.count(), 2, "{diff}");
        assert_eq!(added.count(), 2, "{diff}");
    }

    #[test]
    fn oversized_middles_fall_back_to_a_full_replacement() {
        let a: Vec<String> = (0..2500).map(|n| format!("a{n}\n")).collect();
        let b: Vec<String> = (0..2500).map(|n| format!("b{n}\n")).collect();
        let (a, b) = (a.concat(), b.concat());
        let diff = unified_diff("a", "b", &a, &b);
        assert_eq!(diff.lines().filter(|l| l.starts_with('-')).count(), 2501);
    }

    #[test]
    fn lines_are_classified_for_display() {
        assert_eq!(classify_line("--- /etc/a"), LineKind::Header);
        assert_eq!(classify_line("+++ /etc/a.new-1_1"), LineKind::Header);
        assert_eq!(classify_line("@@ -1 +1 @@"), LineKind::Hunk);
        assert_eq!(classify_line("+added"), LineKind::Added);
        assert_eq!(classify_line("-removed"), LineKind::Removed);
        assert_eq!(classify_line("--removed dash"), LineKind::Removed);
        assert_eq!(classify_line(" same"), LineKind::Context);
    }

    #[test]
    fn helper_path_requires_the_helper_form() {
        let ok = PendingConfig {
            parents: Vec::new(),
            base: "/etc/hosts".into(),
            base_state: BaseState::Missing,
            base_identity: None,
            new_identity: Identity {
                device: 1,
                inode: 1,
                size: 0,
                modified_ns: 0,
                changed_ns: 0,
            },
            new_path: "/etc/hosts.new-1_1".into(),
            new_info: FileInfo {
                size: 0,
                modified: None,
                readable: true,
            },
            version: Some("1_1".into()),
        };
        // The suffix is XBPS-style, so only an XBPS build offers it to the helper.
        assert_eq!(ok.helper_path().is_some(), BACKEND == Backend::Xbps);
    }
}
