// SPDX-License-Identifier: GPL-3.0-or-later

use super::loading::trigger_update;
use super::review::show_pending_changes;
use super::status::update_status_bar;
use super::WindowState;
use crate::backend::package::{PkgMark, PkgState};
use gtk::prelude::*;
use std::rc::Rc;

pub(super) struct Header {
    pub(super) bar: gtk::HeaderBar,
    pub(super) desktop_tools: gtk::Box,
    pub(super) desktop_marks: gtk::Box,
    pub(super) btn_toggle_sidebar: gtk::ToggleButton,
    pub(super) spinner: gtk::Spinner,
    pub(super) btn_update: gtk::Button,
    pub(super) btn_reload: gtk::Button,
    pub(super) btn_mark_upgrades: gtk::Button,
    pub(super) btn_unmark_all: gtk::Button,
    pub(super) btn_apply: gtk::Button,
    pub(super) apply_count_pill: gtk::Label,
    pub(super) menu_button: gtk::MenuButton,
    pub(super) menu_stack: gtk::Stack,
    pub(super) btn_toggle_detail_pane: gtk::ToggleButton,
    pub(super) search_entry: gtk::SearchEntry,
    pub(super) btn_search_name_only: gtk::ToggleButton,
}

impl Header {
    pub(super) fn new(show_details: bool) -> Self {
        let bar = gtk::HeaderBar::new();

        let btn_toggle_sidebar = gtk::ToggleButton::new();
        btn_toggle_sidebar.set_icon_name("sidebar-show-symbolic");
        btn_toggle_sidebar.set_active(true);
        btn_toggle_sidebar.set_tooltip_text(Some("Show package filters (F9)"));

        let spinner = gtk::Spinner::new();
        let btn_update = gtk::Button::from_icon_name("software-update-available-symbolic");
        btn_update.set_tooltip_text(Some("Sync repositories and reload package list"));
        let btn_reload = gtk::Button::from_icon_name("view-refresh-symbolic");
        btn_reload.set_tooltip_text(Some("Reload local package list without syncing (F5)"));
        let btn_mark_upgrades = gtk::Button::from_icon_name("software-update-urgent-symbolic");
        btn_mark_upgrades.set_tooltip_text(Some("Mark All Updates"));
        let btn_unmark_all = gtk::Button::from_icon_name("edit-clear-all-symbolic");
        btn_unmark_all.set_sensitive(false);
        btn_unmark_all.set_tooltip_text(Some("Unmark All"));
        let mark_state_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        mark_state_group.add_css_class("linked");
        mark_state_group.append(&btn_mark_upgrades);
        mark_state_group.append(&btn_unmark_all);

        // The 0.7 header toolbar; narrow windows keep only the essentials.
        let desktop_tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        desktop_tools.append(&btn_toggle_sidebar);
        bar.pack_start(&desktop_tools);
        bar.pack_start(&btn_update);
        let desktop_marks = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        desktop_marks.append(&btn_reload);
        desktop_marks.append(&mark_state_group);
        desktop_tools
            .bind_property("visible", &desktop_marks, "visible")
            .sync_create()
            .build();
        bar.pack_start(&desktop_marks);
        bar.pack_start(&spinner);

        let btn_apply = gtk::Button::new();
        btn_apply.set_sensitive(false);
        btn_apply.add_css_class("suggested-action");
        btn_apply.set_tooltip_text(Some("Review pending changes before applying (Ctrl+Enter)"));
        let apply_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        apply_btn_content.append(&gtk::Image::from_icon_name("object-select-symbolic"));
        let apply_count_pill = crate::ui::dialog_util::count_pill();
        apply_btn_content.append(&apply_count_pill);
        btn_apply.set_child(Some(&apply_btn_content));

        let btn_search_name_only = gtk::ToggleButton::new();
        btn_search_name_only.set_icon_name("edit-find-symbolic");
        btn_search_name_only
            .set_tooltip_text(Some("Search by name only (default: name + description)"));

        let search_entry = gtk::SearchEntry::new();
        search_entry.set_width_request(180);
        search_entry.set_placeholder_text(Some("Search packages\u{2026}"));

        let btn_toggle_detail_pane = gtk::ToggleButton::new();
        btn_toggle_detail_pane.set_icon_name("sidebar-show-right-symbolic");
        btn_toggle_detail_pane.set_active(show_details);
        btn_toggle_detail_pane.set_tooltip_text(Some("Show/hide the detail panel"));
        bar.pack_end(&btn_toggle_detail_pane);

        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_tooltip_text(Some("Menu"));
        let menu_stack = gtk::Stack::new();
        bar.pack_end(&menu_button);

        let search_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        search_group.add_css_class("linked");
        search_group.append(&search_entry);
        search_group.append(&btn_search_name_only);
        bar.pack_end(&search_group);
        bar.pack_end(&btn_apply);

        Self {
            bar,
            desktop_tools,
            desktop_marks,
            btn_toggle_sidebar,
            spinner,
            btn_update,
            btn_reload,
            btn_mark_upgrades,
            btn_unmark_all,
            btn_apply,
            apply_count_pill,
            menu_button,
            menu_stack,
            btn_toggle_detail_pane,
            search_entry,
            btn_search_name_only,
        }
    }
}

pub(super) fn wire_header_buttons(state: &Rc<WindowState>) {
    {
        let btn_update = state.header.btn_update.clone();
        let weak = Rc::downgrade(state);
        btn_update.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, true, false);
        });
    }
    {
        let btn_reload = state.header.btn_reload.clone();
        let weak = Rc::downgrade(state);
        btn_reload.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, false, false);
        });
    }
    {
        let btn_mark_upgrades = state.header.btn_mark_upgrades.clone();
        let weak = Rc::downgrade(state);
        btn_mark_upgrades.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            if !state.store.allows_mark(PkgMark::Upgrade) {
                return;
            }
            let mut names = std::collections::HashSet::new();
            let list = state.store.list();
            let n = list.n_items();
            for i in 0..n {
                if let Some(obj) = crate::backend::package_store::package_obj_at(&list, i) {
                    let p = obj.pkg();
                    if p.state == PkgState::Upgradable && p.mark == PkgMark::None {
                        names.insert(p.name.clone());
                    }
                }
            }
            state.store.set_marks(&names, PkgMark::Upgrade);
            update_status_bar(&state);
        });
    }
    {
        let btn_unmark_all = state.header.btn_unmark_all.clone();
        let weak = Rc::downgrade(state);
        btn_unmark_all.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            state.store.clear_all_marks();
            update_status_bar(&state);
        });
    }
    {
        let btn_apply = state.header.btn_apply.clone();
        let weak = Rc::downgrade(state);
        btn_apply.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            show_pending_changes(&state);
        });
    }
}

pub(super) fn name_controls(state: &Rc<WindowState>) {
    // Explicit names cover controls that become icon-only in narrow windows.
    for (button, label) in [
        (&state.header.btn_update, "Refresh repositories"),
        (&state.header.btn_reload, "Reload cached package data"),
        (&state.header.btn_mark_upgrades, "Mark all updates"),
        (&state.header.btn_unmark_all, "Clear pending changes"),
        (&state.header.btn_apply, "Review pending changes"),
    ] {
        button.update_property(&[gtk::accessible::Property::Label(label)]);
    }
    state
        .header
        .btn_toggle_detail_pane
        .update_property(&[gtk::accessible::Property::Label("Show package details")]);
    state
        .header
        .btn_search_name_only
        .update_property(&[gtk::accessible::Property::Label(
            "Search package names only",
        )]);
    state
        .header
        .search_entry
        .update_property(&[gtk::accessible::Property::Label("Search packages")]);
}
