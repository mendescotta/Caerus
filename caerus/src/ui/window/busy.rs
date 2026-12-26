// SPDX-License-Identifier: GPL-3.0-or-later

use super::external_changes::resume_db_check;
use super::status::show_toast;
use super::WindowState;
use crate::backend::package::PkgMark;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) const BLOCKED_MESSAGE: &str =
    "Wait for the current sync, reload or transaction to finish, then try again.";

/// Whether a transaction, reload or repository sync currently owns the
/// package state, so no new action may start.
pub(super) fn actions_blocked(state: &WindowState) -> bool {
    state.action_busy.get() || state.store.is_loading() || state.syncing.get()
}

/// System-scope Flatpak actions share the privileged session with the
/// window's own actions, so they obey the same busy rules: refused while a
/// sync, reload or transaction runs, and blocking those while they run.
pub(super) fn wire_flatpak_guard(state: &Rc<WindowState>) {
    let Some(page) = &state.workflows.flatpak_page else {
        return;
    };
    let for_begin = Rc::downgrade(state);
    let for_end = Rc::downgrade(state);
    page.guard_system_actions(
        move || {
            let Some(state) = for_begin.upgrade() else {
                return false;
            };
            if actions_blocked(&state) {
                show_toast(&state, BLOCKED_MESSAGE);
                return false;
            }
            set_action_busy(&state, true);
            true
        },
        move || {
            if let Some(state) = for_end.upgrade() {
                set_action_busy(&state, false);
            }
        },
    );
}

pub(super) fn set_loading(state: &Rc<WindowState>, loading: bool) {
    state.workflows.set_loading(loading);
    state.pkg_list.set_loading(loading);
    if loading {
        state.header.spinner.start();
        state.header.btn_update.set_sensitive(false);
        state.header.btn_reload.set_sensitive(false);
        state.header.menu_button.set_sensitive(false);
        state.header.btn_apply.set_sensitive(false);
        state.header.btn_unmark_all.set_sensitive(false);
        state.header.btn_mark_upgrades.set_sensitive(false);
    } else {
        state.header.spinner.stop();
        let available = !actions_blocked(state);
        state.header.btn_update.set_sensitive(available);
        state.header.btn_reload.set_sensitive(available);
        state.header.menu_button.set_sensitive(available);
    }
}

pub(super) fn set_action_busy(state: &Rc<WindowState>, busy: bool) {
    state.action_busy.set(busy);
    let available = !actions_blocked(state);
    state.header.btn_update.set_sensitive(available);
    state.header.btn_reload.set_sensitive(available);
    state.header.menu_button.set_sensitive(available);
    let has_marks = available && state.store.count_marked() > 0;
    state.header.btn_apply.set_sensitive(has_marks);
    state.header.btn_unmark_all.set_sensitive(has_marks);
    state.header.btn_mark_upgrades.set_sensitive(
        available
            && state.store.allows_mark(PkgMark::Upgrade)
            && !state.store.upgradable_names().is_empty(),
    );
    state.pkg_list.widget().set_sensitive(!busy);
    state.detail_pane.widget().set_sensitive(!busy);
    state.sidebar.widget().set_sensitive(!busy);
    // Every page, the narrow actions menu and the review bar can start or
    // change marks; keep them locked while a reviewed sequence is running.
    state.workflows.stack.set_sensitive(!busy);
    state.filter_row.set_sensitive(!busy);
    state.pending_bar.set_sensitive(!busy);
    if !busy {
        resume_db_check(state);
    }
}
