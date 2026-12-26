// SPDX-License-Identifier: GPL-3.0-or-later

use super::removal::force_remove;
use super::status::update_status_bar;
use super::WindowState;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn wire_filters(state: &Rc<WindowState>) {
    {
        let sidebar = state.sidebar.clone();
        let weak = Rc::downgrade(state);
        sidebar.connect_filter_changed(move |mode| {
            let Some(state) = weak.upgrade() else { return };
            crate::ui::filter_sidebar::set_filter_button_label(
                &state.filters_button,
                &crate::ui::filter_sidebar::filter_label(&mode),
            );
            state.filters_button.popdown();
            state.pkg_list.set_filter(mode);
            update_status_bar(&state);
        });
    }
    {
        let sidebar = state.sidebar.clone();
        let weak = Rc::downgrade(state);
        sidebar.connect_repository_changed(move |repo| {
            let Some(state) = weak.upgrade() else { return };
            crate::ui::filter_sidebar::set_filter_button_label(
                &state.repositories_button,
                repo.as_deref()
                    .map_or("All repositories", crate::backend::repo_names::display_repo),
            );
            state.repositories_button.popdown();
            state.pkg_list.set_repository_filter(repo);
            update_status_bar(&state);
        });
    }
}

pub(super) fn wire_selection(state: &Rc<WindowState>) {
    {
        let pkg_list = state.pkg_list.clone();
        let weak = Rc::downgrade(state);
        pkg_list.connect_package_selected(move |pkg| {
            let Some(state) = weak.upgrade() else { return };
            *state.selected_pkg.borrow_mut() = pkg.clone();
            state.detail_pane.show_package(pkg.as_ref());
            if pkg.is_some()
                && state.narrow.get()
                && state.header.btn_toggle_detail_pane.is_active()
            {
                state.workflows.stack.set_visible_child_name("details");
            }
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_jump_to_package(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            if state.pkg_list.select_package_by_name(&pkgname) {
                return;
            }
            state.header.search_entry.set_text("");
            state.pkg_list.set_search("");
            state.sidebar.reset_to_all();
            state.pkg_list.select_package_by_name(&pkgname);
        });
    }
    {
        let pkg_list = state.pkg_list.clone();
        let weak = Rc::downgrade(state);
        pkg_list.connect_marks_changed(move || {
            let Some(state) = weak.upgrade() else { return };
            update_status_bar(&state);

            let refreshed = {
                let mut selected = state.selected_pkg.borrow_mut();
                if let Some(pkg) = selected.as_mut() {
                    if let Some((pkg_state, mark)) = state.store.state_and_mark(&pkg.name) {
                        pkg.state = pkg_state;
                        pkg.mark = mark;
                    }
                }
                selected.clone()
            };
            if let Some(pkg) = refreshed {
                state.detail_pane.show_package(Some(&pkg));
            }
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_mark_changed(move || {
            let Some(state) = weak.upgrade() else { return };
            update_status_bar(&state);
        });
    }
}

pub(super) fn wire_search(state: &Rc<WindowState>) {
    {
        let search_entry = state.header.search_entry.clone();
        let weak = Rc::downgrade(state);
        search_entry.connect_search_changed(move |e| {
            let Some(state) = weak.upgrade() else { return };
            if !e.text().trim().is_empty() {
                state.workflows.stack.set_visible_child_name("packages");
            }
            state.pkg_list.set_search(&e.text());
            update_status_bar(&state);
        });
        crate::ui::dialog_util::clear_on_escape(&state.header.search_entry, || {});
    }
    {
        let btn_search_name_only = state.header.btn_search_name_only.clone();
        let weak = Rc::downgrade(state);
        btn_search_name_only.connect_toggled(move |btn| {
            let Some(state) = weak.upgrade() else { return };
            let name_only = btn.is_active();
            btn.set_tooltip_text(Some(if name_only {
                "Searching by name only (click for name + description)"
            } else {
                "Searching name + description (click for name only)"
            }));
            state.pkg_list.set_search_mode(name_only);
            update_status_bar(&state);
        });
    }
}

pub(super) fn wire_package_requests(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state.pkg_list.connect_force_remove(move |names| {
            if let Some(state) = weak.upgrade() {
                force_remove(&state, names);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.connect_open_package(move |name| {
            if let Some(state) = weak.upgrade() {
                open_package(&state, name);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.pkg_list.connect_reset_filters(move || {
            if let Some(state) = weak.upgrade() {
                state.header.search_entry.set_text("");
                state.pkg_list.set_search("");
                state.sidebar.reset_to_all();
                update_status_bar(&state);
            }
        });
    }
}

fn open_package(state: &Rc<WindowState>, name: &str) {
    state.workflows.stack.set_visible_child_name("packages");
    state.header.search_entry.set_text("");
    state.pkg_list.set_search("");
    state.sidebar.reset_to_all();
    state.header.btn_toggle_detail_pane.set_active(true);
    if state.pkg_list.select_package_by_name(name) && state.narrow.get() {
        state.workflows.stack.set_visible_child_name("details");
    }
}
