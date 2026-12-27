// SPDX-License-Identifier: GPL-3.0-or-later

use super::busy::actions_blocked;
use super::status::show_toast;
use super::WindowState;
use std::rc::Rc;

/// Watches the installed-package database for changes made outside Caerus
/// (a terminal `xbps-install`/`apk add`) and reloads after a quiet period.
pub(super) fn start_db_watch(state: &Rc<WindowState>, snapshot_started: std::time::SystemTime) {
    // Resolving the directory reads xbps.d files: do it off the GTK thread,
    // then create the monitor on the main context.
    let weak = Rc::downgrade(state);
    crate::ui::dialog_util::run_async(crate::backend::db_watch::db_dir, move |dir| {
        let (Some(state), Ok(dir)) = (weak.upgrade(), dir) else {
            return;
        };
        let dir_for_check = dir.clone();
        let weak = Rc::downgrade(&state);
        let watch = crate::backend::db_watch::watch(&dir, move || {
            let Some(state) = weak.upgrade() else { return };
            let txn = crate::backend::db_watch::txn_activity();
            if state
                .db_changes
                .on_event(crate::backend::db_watch::now_ms(), &txn)
            {
                arm_db_timer(&state, crate::backend::db_watch::QUIET_MS);
            }
        });
        let attached = watch.is_some();
        *state.db_watch.borrow_mut() = watch;
        if attached {
            // A write between the initial snapshot and now raised no event:
            // compare the database file's timestamp and, if it is newer,
            // take the normal external-change path once.
            let weak = Rc::downgrade(&state);
            crate::ui::dialog_util::run_async(
                move || {
                    crate::backend::db_watch::db_modified_since(&dir_for_check, snapshot_started)
                },
                move |changed| {
                    let (Some(state), Ok(true)) = (weak.upgrade(), changed) else {
                        return;
                    };
                    let txn = crate::backend::db_watch::txn_activity();
                    if state
                        .db_changes
                        .on_event(crate::backend::db_watch::now_ms(), &txn)
                    {
                        arm_db_timer(&state, crate::backend::db_watch::QUIET_MS);
                    }
                },
            );
        }
    });
}

fn arm_db_timer(state: &Rc<WindowState>, delay_ms: u64) {
    if !state.db_changes.arm_timer() {
        return;
    }
    let weak = Rc::downgrade(state);
    glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms), move || {
        let Some(state) = weak.upgrade() else { return };
        state.db_changes.timer_fired();
        check_external_db_change(&state);
    });
}

/// Re-checks a kept external change once whatever deferred it (a reload,
/// sync, preview, review dialog or a Caerus transaction) has ended.
pub(super) fn resume_db_check(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            check_external_db_change(&state);
        }
    });
}

pub(super) fn check_external_db_change(state: &Rc<WindowState>) {
    use crate::backend::db_watch::{now_ms, txn_activity, Step};
    let blocked = state.review_dialog.borrow().is_some() || actions_blocked(state);
    match state.db_changes.step(now_ms(), &txn_activity(), blocked) {
        Step::Wait(ms) => arm_db_timer(state, ms),
        Step::Reload => {
            let for_toast = state.clone();
            state.store.load_async_with_result(move |result| {
                if result.is_ok() {
                    for_toast.db_changes.reload_succeeded();
                    show_toast(
                        &for_toast,
                        "Package database changed outside Caerus \u{2014} reloaded",
                    );
                } else if for_toast.db_changes.reload_failed(now_ms()) {
                    arm_db_timer(&for_toast, crate::backend::db_watch::QUIET_MS);
                }
            });
        }
        Step::Idle | Step::Defer | Step::Drop => {}
    }
}
