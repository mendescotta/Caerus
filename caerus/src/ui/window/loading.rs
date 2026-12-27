// SPDX-License-Identifier: GPL-3.0-or-later

use super::busy::{actions_blocked, set_loading};
use super::external_changes::resume_db_check;
use super::review::close_review_after_reload;
use super::status::{show_toast, update_status_bar};
use super::WindowState;
use crate::ui::apply_dialog;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn wire_store(state: &Rc<WindowState>) {
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_started(move || {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, true);
            state
                .status_label
                .set_text("Loading package database\u{2026}");
        });
    }
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_finished(move |n| {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, false);
            close_review_after_reload(&state);
            resume_db_check(&state);
            if crate::startup::enabled() {
                crate::startup::trace(format_args!(
                    "loading completed: {n} packages, {} visible",
                    state.pkg_list.visible_counts().0
                ));
                let seen_frame = std::cell::Cell::new(false);
                state.pkg_list.widget().add_tick_callback(move |_, _| {
                    if !seen_frame.replace(true) {
                        return glib::ControlFlow::Continue;
                    }
                    crate::startup::trace("package list frame ready");
                    glib::ControlFlow::Break
                });
            }
            refresh_selected_package(&state);
            update_status_bar(&state);
            refresh_workflow_packages(&state);
            let available = state.pkg_list.available_repositories();
            if cfg!(feature = "apk") {
                // `apk query` over every repository package: not on the GTK thread.
                let state = state.clone();
                crate::ui::dialog_util::run_async(
                    crate::ui::repo_manager::configured_repo_urls,
                    move |urls| {
                        state
                            .sidebar
                            .set_available_repositories(available, &urls.unwrap_or_default());
                    },
                );
            } else {
                state.sidebar.set_available_repositories(
                    available,
                    &crate::ui::repo_manager::configured_repo_urls(),
                );
            }
        });
    }
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_warning({
            let state = state.clone();
            move |msg| {
                if let Some(state) = state.upgrade() {
                    show_toast(&state, msg);
                }
            }
        });
        store.connect_load_error(move |msg| {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, false);
            close_review_after_reload(&state);
            resume_db_check(&state);
            state.workflows.load_error(msg);
            state.pkg_list.set_error(msg);
            // The old list is still there, so its marks can still be applied.
            update_status_bar(&state);
            show_toast(&state, &format!("Error loading packages: {msg}"));
        });
    }
}

/// A reload replaces every list item without a selection-changed signal, so
/// re-read the inspected package (or clear the pane if it is gone) instead of
/// leaving its pre-reload state and actions on screen.
fn refresh_selected_package(state: &Rc<WindowState>) {
    let Some(name) = state.selected_pkg.borrow().as_ref().map(|p| p.name.clone()) else {
        return;
    };
    let current = state.store.package(&name);
    state.detail_pane.show_package(current.as_ref());
    *state.selected_pkg.borrow_mut() = current;
}

fn refresh_workflow_packages(state: &Rc<WindowState>) {
    crate::startup::trace("secondary pages preparation started");
    let list = state.store.list();
    let mut packages: Vec<_> = (0..list.n_items())
        .filter_map(|i| {
            crate::backend::package_store::package_obj_at(&list, i)
                .map(|object| object.pkg().clone())
        })
        .collect();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    state
        .workflows
        .refresh_packages(&packages, state.store.candidate_warning().as_deref());
    crate::startup::trace("secondary pages preparation completed");
}

pub(super) fn do_reload(state: &Rc<WindowState>) {
    state.store.load_async();
}

pub(super) fn trigger_update(state: &Rc<WindowState>, sync_first: bool, silent: bool) {
    if actions_blocked(state) {
        return;
    }
    set_loading(state, true);
    if sync_first {
        state.status_label.set_text(if silent {
            "Requesting authentication to sync repositories\u{2026}"
        } else {
            "Syncing repositories\u{2026}"
        });
        let commands = vec!["SYNC".to_string()];
        state.syncing.set(true);
        if silent {
            let state2 = state.clone();
            let commands_for_history = commands.clone();
            state.session.run_batch(commands, move |success| {
                crate::backend::history::record(&commands_for_history, success);
                state2.syncing.set(false);
                resume_db_check(&state2);
                state2.workflows.sync_finished(success);
                if success {
                    show_toast(&state2, "Repositories synced. Loading package list\u{2026}");
                } else {
                    show_toast(&state2, "Repository sync failed — loading local data.");
                }
                do_reload(&state2);
            });
        } else {
            let state2 = state.clone();
            apply_dialog::run_recorded(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
                &commands,
                "Syncing Repositories",
                move |success| {
                    state2.syncing.set(false);
                    resume_db_check(&state2);
                    state2.workflows.sync_finished(success);
                    if !success {
                        show_toast(
                            &state2,
                            "Repository sync failed — loading local data anyway.",
                        );
                    }
                    do_reload(&state2);
                },
            );
        }
    } else {
        state
            .status_label
            .set_text("Loading package database\u{2026}");
        do_reload(state);
    }
}
