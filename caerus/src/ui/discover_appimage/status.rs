// SPDX-License-Identifier: GPL-3.0-or-later
//! What an update check or a running action means for the user.
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_update::{Release, UpdateCheck, UpdateProgress};
use crate::ui::appimage::{AppStatus, Progress};
use crate::ui::store_parts::AppPage;
use gtk::glib;
use gtk::prelude::*;
use std::sync::Arc;
use std::time::Duration;

/// Chip text and class, plus a longer detail line, for a check result.
pub(super) fn describe_check(
    app: &AppImageApp,
    check: &UpdateCheck,
) -> (&'static str, &'static str, String) {
    let with_integrity = |mut detail: String, release: &Release| {
        if release.sha256.is_none() {
            detail.push_str(" · No published SHA-256 digest");
        }
        detail
    };
    match check {
        UpdateCheck::UpToDate => ("Up to date", "chip-ok", String::new()),
        UpdateCheck::Available(release) if release.tag == app.version => (
            "Update available",
            "chip-warn",
            with_integrity(format!("A new {} build is available", release.tag), release),
        ),
        UpdateCheck::Available(release) => (
            "Update available",
            "chip-warn",
            with_integrity(format!("Update to {} available", release.tag), release),
        ),
        UpdateCheck::VersionUnknown(release) => (
            "Update available",
            "chip-accent",
            with_integrity(format!("Latest release is {}", release.tag), release),
        ),
        UpdateCheck::UnsupportedSource => (
            "Manual updates",
            "chip-accent",
            "Update manually — see upstream".to_string(),
        ),
        UpdateCheck::NoSource => (
            "Manual updates",
            "chip-accent",
            "No update information — update manually".to_string(),
        ),
        UpdateCheck::CheckFailed(message) => ("Check failed", "chip-err", message.clone()),
    }
}

/// An installed app's chip, on its card and its page.
pub(super) fn chip(status: &AppStatus) -> (&'static str, &'static str) {
    match status {
        AppStatus::Missing => ("File missing", "chip-err"),
        AppStatus::Updating(_) => ("Updating…", "chip-accent"),
        AppStatus::Removing => ("Removing…", "chip-warn"),
        AppStatus::Checked(check) if check.release().is_some() => ("Update available", "chip-warn"),
        _ => ("Installed", "chip-ok"),
    }
}

/// Shows `progress` on `page`, now and until the page is filled again or the
/// work ends. `waiting` is said until there is any.
pub(super) fn follow(page: &AppPage, progress: &Progress, waiting: &'static str) {
    let show = move |note: &gtk::Label, bar: &gtk::ProgressBar, progress: &Progress| {
        let now = progress.lock().ok().and_then(|now| *now);
        note.set_text(&now.map_or(waiting.to_string(), UpdateProgress::describe));
        match now.and_then(UpdateProgress::fraction) {
            Some(fraction) => bar.set_fraction(fraction),
            None => bar.pulse(),
        }
    };
    show(&page.note, &page.progress, progress);
    page.note.set_visible(true);
    page.progress.set_visible(true);
    let (note, bar) = (page.note.downgrade(), page.progress.downgrade());
    // Weak: whoever does the work drops it when done.
    let progress = Arc::downgrade(progress);
    let (fills, fill) = (page.fills.clone(), page.fills.get());
    glib::timeout_add_local(Duration::from_millis(150), move || {
        let (Some(note), Some(bar), Some(progress)) =
            (note.upgrade(), bar.upgrade(), progress.upgrade())
        else {
            return glib::ControlFlow::Break;
        };
        if fills.get() != fill {
            return glib::ControlFlow::Break;
        }
        show(&note, &bar, &progress);
        glib::ControlFlow::Continue
    });
}
