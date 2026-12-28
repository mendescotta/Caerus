// SPDX-License-Identifier: GPL-3.0-or-later

use super::loading::trigger_update;
use super::review::show_pending_changes;
use super::WindowState;
use gtk::prelude::*;
use std::rc::Rc;

fn show_shortcuts_dialog(parent: &gtk::ApplicationWindow) {
    let (dlg, outer) = crate::ui::dialog_util::modal_window(
        "Keyboard Shortcuts",
        Some(parent.upcast_ref::<gtk::Window>()),
        false,
        (-1, -1),
        6,
    );

    let shortcuts: &[(&str, &str)] = &[
        (
            "Ctrl+F",
            "Search packages, or the open Discover or AppImages tab",
        ),
        ("Ctrl+Enter", "Review pending changes"),
        (
            "Escape",
            "Go back, clear the search, or close the current dialog",
        ),
        ("F5", "Reload package list"),
        ("F9", "Show package filters"),
        ("Delete", "Mark selected package(s) for removal"),
        (
            "Ctrl+A",
            "Select all visible packages (for right-click bulk actions)",
        ),
        ("Ctrl+,", "Open settings"),
        ("Ctrl+Q", "Quit"),
    ];
    for (key, desc) in shortcuts {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let key_label = gtk::Label::new(Some(key));
        key_label.set_width_chars(10);
        key_label.set_xalign(0.0);
        key_label.add_css_class("heading");
        let desc_label = gtk::Label::new(Some(desc));
        desc_label.set_xalign(0.0);
        desc_label.set_hexpand(true);
        row.append(&key_label);
        row.append(&desc_label);
        outer.append(&row);
    }

    let close_btn = gtk::Button::with_label("Close");
    close_btn.set_halign(gtk::Align::End);
    close_btn.set_margin_top(10);
    {
        let dlg2 = dlg.clone();
        close_btn.connect_clicked(move |_| dlg2.destroy());
    }
    outer.append(&close_btn);

    crate::ui::dialog_util::present_focused(&dlg, &close_btn);
}

pub(super) fn search_has_focus(state: &WindowState) -> bool {
    gtk::prelude::GtkWindowExt::focus(&state.window).is_some_and(|focus| {
        focus == state.header.search_entry || focus.is_ancestor(&state.header.search_entry)
    })
}

/// Ctrl+F: the open store tab's search, else the package search.
pub(super) fn find(state: &WindowState) {
    if state.workflows.focus_store_search() {
        return;
    }
    state.workflows.stack.set_visible_child_name("packages");
    state.header.search_entry.grab_focus();
    let entry = state.header.search_entry.clone();
    glib::idle_add_local_once(move || {
        entry.grab_focus();
    });
}

/// Esc: undoes one thing; false when there was nothing to undo.
pub(super) fn escape(state: &WindowState) -> bool {
    let stack = &state.workflows.stack;
    // Before the package search: one left over from the Packages tab
    // survives while a store tab has something of its own to undo.
    if state.workflows.store_escape() {
        return true;
    }
    if !state.header.search_entry.text().is_empty() {
        state.header.search_entry.set_text("");
    } else if stack.visible_child_name().as_deref() == Some("details") {
        stack.set_visible_child_name("packages");
    } else {
        return false;
    }
    true
}

fn toggle_package_filters(state: &Rc<WindowState>) {
    state.workflows.stack.set_visible_child_name("packages");
    if !state.narrow.get() {
        state
            .header
            .btn_toggle_sidebar
            .set_active(!state.header.btn_toggle_sidebar.is_active());
    } else if let Some(popover) = state.filters_button.popover() {
        if popover.is_visible() {
            popover.popdown();
        } else {
            state.filters_button.popup();
        }
    }
}

pub(super) fn wire_keyboard_shortcuts(state: &Rc<WindowState>) {
    let controller = gtk::EventControllerKey::new();
    let window = state.window.clone();
    let weak = Rc::downgrade(state);
    controller.connect_key_pressed(move |_, key, _keycode, modifiers| {
        let Some(state) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if state.action_busy.get() {
            return glib::Propagation::Stop;
        }
        let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        match key {
            gtk::gdk::Key::f if ctrl => {
                find(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::q if ctrl => {
                state.window.close();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::a
                if ctrl
                    && !search_has_focus(&state)
                    && state.workflows.stack.visible_child_name().as_deref()
                        == Some("packages") =>
            {
                state.pkg_list.select_all();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Escape if escape(&state) => glib::Propagation::Stop,
            gtk::gdk::Key::Return if ctrl => {
                show_pending_changes(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::F5 => {
                trigger_update(&state, false, false);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::F9 => {
                toggle_package_filters(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::question if ctrl => {
                show_shortcuts_dialog(&state.window);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::comma if ctrl => {
                state.header.menu_stack.set_visible_child_name("settings");
                state.header.menu_button.popup();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Delete
                if !search_has_focus(&state)
                    && state.workflows.stack.visible_child_name().as_deref()
                        == Some("packages") =>
            {
                let root = state.window.clone().upcast::<gtk::Window>();
                state.pkg_list.delete_selected(Some(root));
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    window.add_controller(controller);
}
