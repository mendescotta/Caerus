// SPDX-License-Identifier: GPL-3.0-or-later
//! Repository lines in the files of xbps.d(5).
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Enable,
    Disable,
    Remove,
}

/// The new text of a file, or `None` if the change does not touch it.
pub fn change(text: &str, url: &str, change: Change) -> Option<String> {
    let new_line = |line: &str| match (is_enabled(line, url), change) {
        (Some(_), Change::Remove) => None,
        (Some(false), Change::Enable) => Some(format!("repository={url}")),
        (Some(true), Change::Disable) => Some(format!("#repository={url}")),
        _ => Some(line.into()),
    };
    let old: Vec<_> = text.lines().collect();
    let new: Vec<_> = old.iter().filter_map(|line| new_line(line)).collect();
    (old != new).then(|| new.iter().map(|line| format!("{line}\n")).collect())
}

/// The text with the repository at its end, or `None` if it is there already.
pub fn add(text: &str, url: &str) -> Option<String> {
    let line = format!("repository={url}");
    if text.lines().any(|existing| existing == line) {
        return None;
    }
    let is_open = !text.is_empty() && !text.ends_with('\n');
    let end = if is_open { "\n" } else { "" };
    Some(format!("{text}{end}{line}\n"))
}

/// `None` if the line is not about this repository.
fn is_enabled(line: &str, url: &str) -> Option<bool> {
    let line = line.trim();
    let commented = line.strip_prefix('#');
    let value = commented.unwrap_or(line).strip_prefix("repository=")?;
    (value.trim() == url).then_some(commented.is_none())
}
