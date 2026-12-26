// SPDX-License-Identifier: GPL-3.0-or-later

use super::loading::trigger_update;
use super::review::show_pending_changes;
use super::status::update_status_bar;
use super::WindowState;
use crate::backend::package::{PkgMark, PkgState};
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn wire_header_buttons(state: &Rc<WindowState>) {
    {
        let btn_update = state.btn_update.clone();
        let weak = Rc::downgrade(state);
        btn_update.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, true, false);
        });
    }
    {
        let btn_reload = state.btn_reload.clone();
        let weak = Rc::downgrade(state);
        btn_reload.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, false, false);
        });
    }
    {
        let btn_mark_upgrades = state.btn_mark_upgrades.clone();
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
        let btn_unmark_all = state.btn_unmark_all.clone();
        let weak = Rc::downgrade(state);
        btn_unmark_all.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            state.store.clear_all_marks();
            update_status_bar(&state);
        });
    }
    {
        let btn_apply = state.btn_apply.clone();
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
        (&state.btn_update, "Refresh repositories"),
        (&state.btn_reload, "Reload cached package data"),
        (&state.btn_mark_upgrades, "Mark all updates"),
        (&state.btn_unmark_all, "Clear pending changes"),
        (&state.btn_apply, "Review pending changes"),
    ] {
        button.update_property(&[gtk::accessible::Property::Label(label)]);
    }
    state
        .btn_toggle_detail_pane
        .update_property(&[gtk::accessible::Property::Label("Show package details")]);
    state
        .btn_search_name_only
        .update_property(&[gtk::accessible::Property::Label(
            "Search package names only",
        )]);
    state
        .search_entry
        .update_property(&[gtk::accessible::Property::Label("Search packages")]);
}
