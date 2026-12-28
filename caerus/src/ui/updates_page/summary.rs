// SPDX-License-Identifier: GPL-3.0-or-later
//! What an upgrade would include, in numbers and words.
use super::{UpdatesPage, UpgradeRequest};
use crate::backend::package::{pkg_format_size, Package, PackageObject, PkgState};
use gio::prelude::*;

/// One pass over the store's result: see `UpdatesPage::summarize`.
#[derive(Default)]
pub(super) struct Summary {
    pub(super) available: usize,
    pub(super) held: usize,
    pub(super) included_names: Vec<String>,
    pub(super) included_bytes: u64,
}

pub(super) fn is_available(pkg: &Package) -> bool {
    pkg.state == PkgState::Upgradable && !pkg.is_held_back()
}

/// Text for the action bar button.
pub(super) fn action_label(included: usize, available: usize) -> String {
    if available > 0 && included == available {
        "Upgrade all".to_string()
    } else {
        format!("Upgrade selected ({included})")
    }
}

/// Subtitle of the card: total download of the included rows.
pub(super) fn download_summary(included: usize, bytes: u64) -> String {
    if included == 0 {
        "No updates selected".to_string()
    } else if bytes == 0 {
        "No download required".to_string()
    } else {
        format!("Total download: {}", pkg_format_size(bytes))
    }
}

impl UpdatesPage {
    // ---- data ------------------------------------------------------------

    /// Available/held counts and the included (available, not excluded) rows,
    /// in one pass over the store instead of a separate scan for each: this
    /// runs on every render (every toggle, load and sync) and again in
    /// `upgrade_request`.
    pub(super) fn summarize(&self) -> Summary {
        let excluded = self.inner.excluded.borrow();
        let mut summary = Summary::default();
        for i in 0..self.inner.store.n_items() {
            if let Some(object) = self.inner.store.item(i).and_downcast::<PackageObject>() {
                let pkg = object.pkg();
                if pkg.is_held_back() {
                    summary.held += 1;
                } else {
                    summary.available += 1;
                }
                if is_available(&pkg) && !excluded.contains(&pkg.name) {
                    summary.included_names.push(pkg.name.clone());
                    summary.included_bytes =
                        summary.included_bytes.saturating_add(pkg.download_size);
                }
            }
        }
        summary
    }

    /// Counts: (available, held back).
    pub(super) fn counts(&self) -> (usize, usize) {
        let s = self.summarize();
        (s.available, s.held)
    }

    /// Names and total download of the included (available, not excluded) rows.
    #[cfg(test)]
    pub(super) fn included(&self) -> (Vec<String>, u64) {
        let s = self.summarize();
        (s.included_names, s.included_bytes)
    }

    pub(super) fn upgrade_request(&self) -> UpgradeRequest {
        let summary = self.summarize();
        if summary.available > 0 && summary.included_names.len() == summary.available {
            UpgradeRequest::All
        } else {
            UpgradeRequest::Selected(summary.included_names)
        }
    }
}
