// SPDX-License-Identifier: GPL-3.0-or-later

use super::apply::on_apply_clicked;
use super::busy::{actions_blocked, BLOCKED_MESSAGE};
use super::external_changes::resume_db_check;
use super::status::{show_toast, update_status_bar};
use super::WindowState;
use crate::backend::package::PkgMark;
use gtk::prelude::*;
use std::rc::Rc;

/// The Pending Changes dialog is gone: resume any reload it deferred. The
/// check runs from an idle callback because "Review transaction" destroys the
/// dialog first and only then marks the window busy for its preview.
fn review_closed(state: &Rc<WindowState>) {
    if state.review_open.replace(false) {
        *state.review_dialog.borrow_mut() = None;
        resume_db_check(state);
    }
}

/// A reload replaced the package list: an open Pending Changes dialog would
/// show stale marks, so close it and say why.
pub(super) fn close_review_after_reload(state: &Rc<WindowState>) {
    let dialog = state
        .review_dialog
        .borrow()
        .as_ref()
        .and_then(glib::WeakRef::upgrade);
    if let Some(dialog) = dialog {
        dialog.destroy();
        show_toast(
            state,
            "Package list reloaded \u{2014} review pending changes again.",
        );
    }
}

pub(super) fn show_pending_changes(state: &Rc<WindowState>) {
    use crate::ui::dialog_util::{modal_window, present_focused};
    // The dialog lists the marks as they are now and "Review transaction"
    // re-reads them, so nothing may replace the package list underneath it.
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    if state.review_open.get() {
        return;
    }
    state.review_open.set(true);
    let (dialog, content) = modal_window(
        "Pending Changes",
        Some(state.window.upcast_ref()),
        true,
        (600, 460),
        12,
    );
    *state.review_dialog.borrow_mut() = Some(dialog.downgrade());
    let note = gtk::Label::new(Some(if cfg!(feature = "apk") {
        "Review installs first, then upgrades, then removals. Remaining choices stay queued for the next review. The next screen includes dependency and version changes."
    } else {
        "Review installs and upgrades first, then removals. Removals with unused dependencies are reviewed last. Remaining choices stay queued. The next screen includes dependency and version changes."
    }));
    note.set_wrap(true);
    note.set_xalign(0.0);
    content.append(&note);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    for mark in [
        PkgMark::Install,
        PkgMark::Upgrade,
        PkgMark::Remove,
        PkgMark::Purge,
    ] {
        let mut names = state.store.marked_names(mark);
        names.sort();
        for name in names {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let label = gtk::Label::new(Some(&format!(
                "{name} · {}",
                match mark {
                    PkgMark::Install => "Install",
                    PkgMark::Upgrade => "Upgrade",
                    PkgMark::Remove => "Remove",
                    PkgMark::Purge => "Remove with unused dependencies",
                    PkgMark::None => "",
                }
            )));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_wrap(true);
            let remove = gtk::Button::with_label("Unmark");
            remove.update_property(&[gtk::accessible::Property::Label(&format!("Unmark {name}"))]);
            row.append(&label);
            row.append(&remove);
            list.append(&row);
            let weak = Rc::downgrade(state);
            let row_weak = row.downgrade();
            remove.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.store.set_mark(&name, PkgMark::None);
                    update_status_bar(&state);
                    state.detail_pane.refresh_actions();
                    if let Some(row) = row_weak.upgrade() {
                        row.set_sensitive(false);
                        row.set_visible(false);
                    }
                }
            });
        }
    }
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list));
    content.append(&scroll);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Keep editing");
    let review = gtk::Button::with_label("Review transaction");
    review.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&review);
    content.append(&actions);
    {
        // Weak: the buttons are children of the dialog, so a strong
        // reference would keep it (and `review_open`) alive forever.
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        let dialog = dialog.downgrade();
        review.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.destroy();
            }
            if let Some(state) = weak.upgrade() {
                on_apply_clicked(&state);
            }
        });
    }
    // Every way the dialog can go away (buttons, Escape, the window close
    // button, destroy) must release the reload deferral.
    {
        let weak = Rc::downgrade(state);
        dialog.connect_close_request(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(state);
        dialog.connect_unmap(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
        });
        let weak = Rc::downgrade(state);
        dialog.connect_destroy(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
        });
    }
    present_focused(&dialog, &review);
}
