// SPDX-License-Identifier: GPL-3.0-or-later

use super::WindowState;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

pub(super) const VERTICAL_PANEL_DETAIL_WIDTH: i32 = 334;

pub(super) fn set_right_paned_position(right_paned: &gtk::Paned, available_width_hint: i32) {
    // A surface resize arrives before the paned gets its new allocation.
    // Use the new content width instead of the previous narrow allocation.
    right_paned.set_position((available_width_hint - VERTICAL_PANEL_DETAIL_WIDTH).max(200));
    // GTK shifts and clamps that position when the allocation changes, so
    // correct it against the actual width afterwards. Behind another page the
    // paned gets no allocation until it is shown: wait for that.
    if right_paned.is_mapped() {
        correct_right_paned_position(right_paned);
        return;
    }
    let handler = Rc::new(Cell::new(None));
    let id = right_paned.connect_map({
        let handler = handler.clone();
        move |paned| {
            if let Some(id) = handler.take() {
                paned.disconnect(id);
                correct_right_paned_position(paned);
            }
        }
    });
    handler.set(Some(id));
}

/// Wait one layout frame, then place the divider and stop ticking.
fn correct_right_paned_position(right_paned: &gtk::Paned) {
    let allocated_once = Cell::new(false);
    right_paned.add_tick_callback(move |paned, _| {
        if !allocated_once.replace(true) {
            return glib::ControlFlow::Continue;
        }
        paned.set_position((paned.width() - VERTICAL_PANEL_DETAIL_WIDTH).max(200));
        glib::ControlFlow::Break
    });
}

pub(super) fn wire_panels(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state
            .header
            .btn_toggle_detail_pane
            .connect_toggled(move |button| {
                if let Some(state) = weak.upgrade() {
                    state.detail_pane.widget().set_visible(button.is_active());
                    if state.narrow.get() {
                        if button.is_active() && state.selected_pkg.borrow().is_some() {
                            state.workflows.stack.set_visible_child_name("details");
                        } else if state.workflows.stack.visible_child_name().as_deref()
                            == Some("details")
                        {
                            state.workflows.stack.set_visible_child_name("packages");
                        }
                    }
                }
            });
    }

    {
        let weak = Rc::downgrade(state);
        state
            .header
            .btn_toggle_sidebar
            .connect_toggled(move |button| {
                if let Some(state) = weak.upgrade() {
                    if !state.narrow.get() {
                        state.sidebar.widget().set_visible(button.is_active());
                    }
                }
            });
    }
}

pub(super) fn wire_resize(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    state.window.connect_realize(move |window| {
        if let Some(surface) = window.surface() {
            let weak = weak.clone();
            surface.connect_width_notify(move |_| queue_adaptive_layout(weak.clone()));
        }
        queue_adaptive_layout(weak.clone());
    });
}

// Respond to actual surface resizes instead of keeping the frame clock running
// while idle. Defer reparenting until GTK has finished its current allocation.
fn queue_adaptive_layout(weak: std::rc::Weak<WindowState>) {
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            let width = state.window.surface().map_or(0, |surface| surface.width());
            if width > 0 {
                update_adaptive_layout(&state, width);
            }
        }
    });
}

const NARROW_BREAKPOINT: i32 = 1000;

pub(super) fn update_adaptive_layout(state: &Rc<WindowState>, width: i32) {
    // The desktop header sets the window's minimum width, so the window can
    // never shrink below it; switch just above that wall (theme-dependent).
    if !state.narrow.get() {
        state
            .wide_header_min
            .set(state.header.bar.measure(gtk::Orientation::Horizontal, -1).0);
    }
    // `width` is the surface width, which includes client-side shadows.
    let shadow = state
        .window
        .surface()
        .map_or(0, |surface| (surface.width() - state.window.width()).max(0));
    let narrow = width < NARROW_BREAKPOINT.max(state.wide_header_min.get() + shadow + 24);
    state
        .sidebar
        .place_filters(narrow, &state.filters_button, &state.repositories_button);
    state
        .sidebar
        .widget()
        .set_visible(!narrow && state.header.btn_toggle_sidebar.is_active());
    state.filter_row.set_visible(narrow);
    state.header.btn_toggle_sidebar.set_visible(!narrow);
    state.header.desktop_tools.set_visible(!narrow);
    state
        .header
        .search_entry
        .set_width_request(if narrow { 140 } else { 180 });
    state.pkg_list.set_narrow(narrow);
    state.workflows.discovery.set_narrow(narrow);
    if let Some(page) = &state.workflows.flatpak_page {
        page.set_narrow(narrow);
    }
    state.workflows.appimage_page.set_narrow(narrow);
    if state.narrow.replace(narrow) != narrow {
        let detail = state.detail_pane.widget();
        // The header holds navigation on desktop; narrow windows use a bottom bar.
        if narrow {
            state
                .header
                .bar
                .set_title_widget(Some(&gtk::Label::new(None)));
            state.root_box.append(&state.workflows.navigation);
        } else {
            state.root_box.remove(&state.workflows.navigation);
            state
                .header
                .bar
                .set_title_widget(Some(&state.workflows.navigation));
        }
        if narrow {
            state.right_paned.set_end_child(None::<&gtk::Widget>);
            state.detail_page.append(detail);
            state
                .workflows
                .stack
                .add_named(&state.detail_page, Some("details"));
        } else {
            if state.workflows.stack.visible_child_name().as_deref() == Some("details") {
                state.workflows.stack.set_visible_child_name("packages");
            }
            state.detail_page.remove(detail);
            state.workflows.stack.remove(&state.detail_page);
            state.right_paned.set_end_child(Some(detail));
            let sidebar = if state.sidebar.widget().is_visible() {
                crate::ui::filter_sidebar::FULL_WIDTH
            } else {
                0
            };
            set_right_paned_position(&state.right_paned, width - sidebar);
        }
    }
}
