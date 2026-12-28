// SPDX-License-Identifier: GPL-3.0-or-later
use super::summary::{action_label, download_summary};

#[test]
fn action_label_switches_between_all_and_selected() {
    assert_eq!(action_label(14, 14), "Upgrade all");
    assert_eq!(action_label(12, 14), "Upgrade selected (12)");
    assert_eq!(action_label(0, 14), "Upgrade selected (0)");
    assert_eq!(action_label(0, 0), "Upgrade selected (0)");
}

#[test]
fn download_summary_covers_empty_zero_and_sized_selections() {
    assert_eq!(download_summary(0, 0), "No updates selected");
    assert_eq!(download_summary(3, 0), "No download required");
    assert_eq!(
        download_summary(2, 2 * 1_048_576),
        "Total download: 2.0 MiB"
    );
}
