// SPDX-License-Identifier: GPL-3.0-or-later

use super::loading::trigger_update;
use super::status::update_status_bar;
use super::upgrade::{on_full_upgrade_clicked, on_upgrade_selected};
use super::WindowState;
use crate::ui::updates_page::UpgradeRequest;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn wire_pages(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .stack
            .connect_visible_child_name_notify(move |_| {
                if let Some(state) = weak.upgrade() {
                    update_status_bar(&state);
                }
            });
    }

    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .discover_button
            .connect_visible_notify(move |button| {
                if let Some(state) = weak.upgrade() {
                    if !button.get_visible()
                        && state.workflows.stack.visible_child_name().as_deref() == Some("discover")
                    {
                        state.workflows.stack.set_visible_child_name("packages");
                    }
                }
            });
    }
}

pub(super) fn wire_page_actions(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state.workflows.refresh.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                trigger_update(&state, true, false);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.connect_upgrade(move |request| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            match request {
                // Everything included: today's full system upgrade and review.
                UpgradeRequest::All => on_full_upgrade_clicked(&state),
                UpgradeRequest::Selected(names) => on_upgrade_selected(&state, &names),
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.history.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                crate::ui::history_dialog::show(Some(state.window.upcast_ref()));
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .discovery
            .connect_store(state.store.clone(), move || {
                if let Some(state) = weak.upgrade() {
                    state.detail_pane.refresh_actions();
                    update_status_bar(&state);
                }
            });
    }
}
