// SPDX-License-Identifier: GPL-3.0-or-later

use super::apply_plan::reviewed_command;
use super::busy::{actions_blocked, set_action_busy};
use super::review::show_pending_changes;
use super::status::{show_toast, update_status_bar};
use super::WindowState;
use crate::backend::package::{PkgMark, PkgState};
use crate::backend::transaction_preview::PreviewOp;
use crate::ui::apply_confirm;
use crate::ui::apply_dialog;
use gtk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn held_back_note(held: &[String]) -> String {
    const SHOWN: usize = 5;
    if held.is_empty() {
        return String::new();
    }
    let mut names = held
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if held.len() > SHOWN {
        names.push_str(&format!(", +{} more", held.len() - SHOWN));
    }
    format!(" {} held back: {names}.", held.len())
}

pub(super) fn on_full_upgrade_clicked(state: &Rc<WindowState>) {
    if actions_blocked(state) {
        return;
    }
    set_action_busy(state, true);
    let state_after_sync = state.clone();
    apply_dialog::run_recorded_until_closed(
        Some(state.window.upcast_ref()),
        &state.session_dyn,
        &["SYNC".to_string()],
        "Syncing Repositories",
        String::new(),
        move |success| {
            state_after_sync.workflows.sync_finished(success);
            if !success {
                set_action_busy(&state_after_sync, false);
                show_toast(
                    &state_after_sync,
                    "Repository sync failed; upgrade was not started.",
                );
                return;
            }
            let state_after_reload = state_after_sync.clone();
            state_after_sync
                .store
                .load_async_with_result(move |result| {
                    if let Err(err) = result {
                        set_action_busy(&state_after_reload, false);
                        show_toast(
                            &state_after_reload,
                            &format!("Could not reload package state: {err}"),
                        );
                        return;
                    }
                    preview_full_upgrade(&state_after_reload);
                });
        },
    );
}

/// A subset from the Updates page. Selection maps onto package marks, so the
/// pending-changes review and the dependency-aware preview apply unchanged:
/// replace the upgrade selection while preserving other queued actions.
pub(super) fn on_upgrade_selected(state: &Rc<WindowState>, names: &[String]) {
    if actions_blocked(state) || names.is_empty() || !state.store.allows_mark(PkgMark::Upgrade) {
        return;
    }
    let chosen = selected_upgrade_names(names, &state.store.state_and_mark_snapshot());
    // Nothing left to upgrade (e.g. every selected package is queued for
    // another action): keep the existing Upgrade marks rather than drop them.
    if chosen.is_empty() {
        return;
    }
    let stale: HashSet<String> = state
        .store
        .marked_names(PkgMark::Upgrade)
        .into_iter()
        .filter(|name| !chosen.contains(name))
        .collect();
    state.store.set_marks(&stale, PkgMark::None);
    state.store.set_marks(&chosen, PkgMark::Upgrade);
    state.detail_pane.refresh_actions();
    update_status_bar(state);
    show_pending_changes(state);
}

fn selected_upgrade_names(
    names: &[String],
    snapshot: &HashMap<String, (PkgState, PkgMark)>,
) -> HashSet<String> {
    names
        .iter()
        .filter(|name| {
            snapshot.get(*name).is_some_and(|(state, mark)| {
                *state == PkgState::Upgradable && matches!(mark, PkgMark::None | PkgMark::Upgrade)
            })
        })
        .cloned()
        .collect()
}

fn preview_full_upgrade(state: &Rc<WindowState>) {
    let upgrades = state.store.upgradable_names();
    let held_note = held_back_note(&state.store.held_back_names());
    state
        .status_label
        .set_text("Checking full upgrade transaction…");
    let state_for_preview = state.clone();
    #[cfg(feature = "apk")]
    let preview_ops = vec![PreviewOp::FullUpgrade];
    #[cfg(not(feature = "apk"))]
    let preview_ops = vec![PreviewOp::UpdateAll];
    state
        .store
        .preview_transaction_async(preview_ops, move |preview| {
            let state_for_confirm = state_for_preview.clone();
            let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
                String::new,
                crate::backend::transaction_preview::TransactionPreview::changes,
            );
            if matches!(&preview, Some(Ok(p)) if p.items.is_empty()) {
                set_action_busy(&state_for_preview, false);
                state_for_preview
                    .status_label
                    .set_text(&format!("Everything is already up to date.{held_note}"));
                return;
            }
            let command = reviewed_command("UPGRADE", preview.as_ref());
            apply_confirm::confirm(
                Some(state_for_preview.window.upcast_ref()),
                &[],
                &upgrades,
                &[],
                &[],
                preview,
                move |confirmed| {
                    if !confirmed {
                        set_action_busy(&state_for_confirm, false);
                        update_status_bar(&state_for_confirm);
                        return;
                    }
                    let state_after_upgrade = state_for_confirm.clone();
                    apply_dialog::run_recorded_until_closed(
                        Some(state_for_confirm.window.upcast_ref()),
                        &state_for_confirm.session_dyn,
                        std::slice::from_ref(&command),
                        "Full System Upgrade",
                        changes.clone(),
                        move |success| {
                            let state_after_reload = state_after_upgrade.clone();
                            state_after_upgrade
                                .store
                                .load_async_with_result(move |result| {
                                    set_action_busy(&state_after_reload, false);
                                    match result {
                                        Ok(()) if success => {
                                            show_toast(&state_after_reload, "Upgrade complete.");
                                        }
                                        Ok(()) => show_toast(
                                            &state_after_reload,
                                            "Upgrade failed or was incomplete; see log.",
                                        ),
                                        Err(err) => show_toast(
                                            &state_after_reload,
                                            &format!("Could not reload package state: {err}"),
                                        ),
                                    }
                                });
                        },
                    );
                },
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_upgrades_preserve_other_marks_and_ignore_old_rows() {
        let snapshot = HashMap::from([
            ("new".into(), (PkgState::Upgradable, PkgMark::None)),
            ("already".into(), (PkgState::Upgradable, PkgMark::Upgrade)),
            ("remove".into(), (PkgState::Upgradable, PkgMark::Remove)),
            ("purge".into(), (PkgState::Upgradable, PkgMark::Purge)),
            ("install".into(), (PkgState::Upgradable, PkgMark::Install)),
            ("installed".into(), (PkgState::Installed, PkgMark::None)),
        ]);
        let names = [
            "new",
            "already",
            "remove",
            "purge",
            "install",
            "installed",
            "gone",
        ]
        .map(str::to_string);
        assert_eq!(
            selected_upgrade_names(&names, &snapshot),
            HashSet::from(["new".into(), "already".into()])
        );
    }

    #[test]
    fn held_back_note_lists_and_truncates() {
        assert_eq!(held_back_note(&[]), "");
        assert_eq!(
            held_back_note(&["a".to_string(), "b".to_string()]),
            " 2 held back: a, b."
        );
        let many: Vec<String> = (0..7).map(|i| format!("p{i}")).collect();
        assert_eq!(
            held_back_note(&many),
            " 7 held back: p0, p1, p2, p3, p4, +2 more."
        );
    }
}
