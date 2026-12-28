// SPDX-License-Identifier: GPL-3.0-or-later
//! Comparing a file with its new version.
use super::{chain_intact, identify, open_regular, BaseState, PendingConfig};
use caerus_core::pending::Identity;
use std::fs;
use std::io::Read;
use std::io::{self};
use std::path::Path;

/// Largest file read for a diff.
pub(super) const MAX_DIFF_BYTES: u64 = 1024 * 1024;

/// Largest `lines(old) * lines(new)` the exact comparison will handle.
const MAX_LCS_CELLS: usize = 4_000_000;

const CONTEXT: usize = 3;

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
