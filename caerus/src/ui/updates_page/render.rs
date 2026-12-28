// SPDX-License-Identifier: GPL-3.0-or-later
//! Showing the state of the page.
use super::summary::{action_label, download_summary};
use super::{Chip, Freshness, UpdatesPage};
use gtk::prelude::*;

impl UpdatesPage {
    pub(super) fn freshness_text(&self) -> String {
        match self.inner.freshness.get() {
            Freshness::NotRefreshed => {
                "Repositories have not been refreshed in this session".into()
            }
            Freshness::Failed => {
                "Repository refresh failed. Displaying cached data; use Check again to retry".into()
            }
            Freshness::Ok => format!(
                "Last refresh {}",
                self.inner
                    .last_sync
                    .borrow()
                    .as_deref()
                    .unwrap_or("just now")
            ),
        }
    }

    /// Recompute everything derived from the model, selection and state.
    pub(super) fn render(&self) {
        let inner = &self.inner;
        let summary = self.summarize();
        let (available, held) = (summary.available, summary.held);
        inner
            .chip_available
            .set_label(&format!("Available · {available}"));
        inner.chip_held.set_label(&format!("Held back · {held}"));
        let (included, bytes) = (summary.included_names, summary.included_bytes);
        let freshness = self.freshness_text();
        inner.header.set_subtitle(&if available > 0 {
            format!(
                "{} of {available} update{} included · {freshness}",
                included.len(),
                if available == 1 { "" } else { "s" }
            )
        } else {
            freshness
        });

        let holding = inner.chip.get() == Chip::Held;
        inner.card_title.set_text(if holding {
            "Held back"
        } else {
            "Available updates"
        });
        inner.card_sub.set_text(&if holding {
            "On hold, so they are excluded from upgrades. Release the hold to update them."
                .to_string()
        } else {
            download_summary(included.len(), bytes)
        });

        inner
            .upgrade
            .set_label(&action_label(included.len(), available));
        let ready = inner.has_data.get() && !inner.loading.get() && !included.is_empty();
        inner.upgrade.set_sensitive(ready);

        let shown = if holding { held } else { available };
        if inner.loading.get() {
            inner.state.set_visible_child_name("loading");
        } else if inner.has_data.get() {
            if shown == 0 {
                let (title, subtitle) = if holding {
                    ("Nothing is held back", "")
                } else {
                    match inner.freshness.get() {
                        Freshness::Failed => (
                            "No updates in cached data",
                            "The latest repository refresh failed.",
                        ),
                        Freshness::NotRefreshed => (
                            "No updates in cached data",
                            "Check again to refresh repositories.",
                        ),
                        Freshness::Ok => ("Your system is up to date", ""),
                    }
                };
                inner.empty.set("object-select-symbolic", title, subtitle);
                inner.state.set_visible_child_name("empty");
            } else {
                inner.state.set_visible_child_name("list");
            }
        }
        let list_visible = inner.state.visible_child_name().as_deref() == Some("list");
        inner.action_bar.set_visible(list_visible && !holding);
        inner.action_note.set_text(
            "Upgrading asks for administrator authorization. Dependencies are reviewed first.",
        );
    }
}
