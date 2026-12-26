// SPDX-License-Identifier: GPL-3.0-or-later

use super::geometry::WindowGeometry;
use super::status::show_toast;
use super::WindowState;
use crate::ui::dialog_util::Unfinished;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

pub(super) fn wire_quit(state: &Rc<WindowState>) {
    use crate::ui::filter_sidebar::Section;
    let window = state.window.clone();
    let weak = Rc::downgrade(state);
    let quit_anyway = Rc::new(Cell::new(false));
    window.connect_close_request(move |win| {
        let Some(state) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if state.action_busy.get() {
            return glib::Propagation::Stop;
        }
        if state.workflows.firmware_page.is_installing() {
            show_toast(&state, "Wait for the firmware update to finish.");
            return glib::Propagation::Stop;
        }
        if Unfinished::any() && !quit_anyway.get() {
            ask_to_quit(win, &quit_anyway);
            return glib::Propagation::Stop;
        }
        WindowGeometry {
            width: win.width(),
            height: win.height(),
            sync_at_launch: state.sync_at_launch.get(),
            search_name_only_default: state.search_name_only_default.get(),
            section_expanded: Section::ALL.map(|s| state.sidebar.is_expanded(s)),
            section_visible: Section::ALL.map(|s| state.sidebar.section_widget(s).get_visible()),
            detail_pane_visible: state.header.btn_toggle_detail_pane.is_active(),
            status_bar_visible: state.status_bar.get_visible(),
            stale_repos_visible: state.sidebar.show_stale_repositories(),
            auto_close_on_success: state.auto_close_on_success.get(),
            discovery_visible: state.workflows.discover_button.get_visible(),
            color_scheme: state.color_scheme.get(),
            theme: state.theme.get(),
            desktop_accent: state.desktop_accent.get(),
            flatpak_scope: state.flatpak_scope.get(),
        }
        .save();
        state.pkg_list.flush_column_layout();
        state.session.shutdown();
        glib::Propagation::Proceed
    });
}

/// Asks before quitting cuts off AppImage work. Not a plain refusal: a
/// download can take long, and has no Cancel of its own.
fn ask_to_quit(window: &gtk::ApplicationWindow, quit_anyway: &Rc<Cell<bool>>) {
    let ask = gtk::AlertDialog::builder()
        .modal(true)
        .message("Quit while an AppImage is being changed?")
        .detail("It has not finished downloading, installing or being removed.")
        .buttons(["Keep Working", "Quit Anyway"])
        .cancel_button(0)
        .default_button(0)
        .build();
    let weak = window.downgrade();
    let quit_anyway = quit_anyway.clone();
    ask.choose(Some(window), gio::Cancellable::NONE, move |choice| {
        if let (Some(window), Ok(1)) = (weak.upgrade(), choice) {
            quit_anyway.set(true);
            window.close();
        }
    });
}
