// SPDX-License-Identifier: GPL-3.0-or-later
//! What the list and the preview say about a file.
use crate::backend::pending_configs::{BaseState, Diff, FileInfo, PendingConfig};
use gtk::prelude::*;

/// Diff lines turned into widgets; the rest is summarised.
pub(super) const MAX_SHOWN_LINES: usize = 2000;

/// The lines of a diff as shown: split on `\n` only, so a carriage return
/// (a CRLF-to-LF change) stays visible as a marker instead of vanishing.
pub(super) fn preview_lines(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split_terminator('\n')
        .map(|line| line.replace('\r', "\u{240d}"))
}

/// Whether the user saw everything that "Use new version" would install:
/// a complete text diff (or no difference), not a size or binary notice and
/// not a diff with lines cut off.
pub(super) fn fully_reviewed(diff: &Diff) -> bool {
    match diff {
        Diff::Identical => true,
        Diff::Text(text) => text.split_terminator('\n').count() <= MAX_SHOWN_LINES,
        _ => false,
    }
}

fn format_time(time: Option<std::time::SystemTime>) -> Option<String> {
    let secs = time?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    glib::DateTime::from_unix_local(i64::try_from(secs).ok()?)
        .ok()?
        .format("%Y-%m-%d %H:%M")
        .ok()
        .map(Into::into)
}

fn describe_file(label: &str, info: &FileInfo) -> String {
    let mut parts = vec![format!("{label}: {}", glib::format_size(info.size))];
    if let Some(time) = format_time(info.modified) {
        parts.push(format!("modified {time}"));
    }
    if !info.readable {
        parts.push("cannot read as your user".to_string());
    }
    parts.join(", ")
}

pub(super) fn summary_of(item: &PendingConfig) -> String {
    let mut text = match &item.version {
        Some(version) => format!("New version {version}"),
        None => "New version".to_string(),
    };
    text.push_str(&format!(" \u{b7} {}", describe_file("new", &item.new_info)));
    text.push_str(&match &item.base_state {
        BaseState::Regular(info) => format!("\n{}", describe_file("current", info)),
        BaseState::Missing => "\nThere is no current file".to_string(),
        BaseState::Unsupported(what) => {
            format!("\nThe current path is {what}; Caerus will not replace it")
        }
    });
    text
}

pub(super) fn row_for(item: &PendingConfig) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let title = gtk::Label::new(Some(&item.base.display().to_string()));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    title.set_tooltip_text(Some(&item.new_path.display().to_string()));
    content.append(&title);
    let version = gtk::Label::new(Some(&match &item.version {
        Some(version) => format!("new version {version}"),
        None => "new version".to_string(),
    }));
    version.set_xalign(0.0);
    version.add_css_class("dim-label");
    content.append(&version);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row
}

/// Comparisons that completed: the user saw what can be shown.
pub(super) fn reviewable(diff: &Diff) -> bool {
    matches!(
        diff,
        Diff::Text(_) | Diff::Identical | Diff::Binary | Diff::TooLarge
    )
}
