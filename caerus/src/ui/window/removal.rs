// SPDX-License-Identifier: GPL-3.0-or-later

use super::busy::{actions_blocked, BLOCKED_MESSAGE};
use super::maintenance::run_maintenance_command;
use super::status::show_toast;
use super::WindowState;
use crate::backend::package::PkgState;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn on_remove_orphans_clicked(state: &Rc<WindowState>) {
    let mut orphans = Vec::new();
    let list = state.store.list();
    let n = list.n_items();
    for i in 0..n {
        if let Some(obj) = crate::backend::package_store::package_obj_at(&list, i) {
            if obj.pkg().is_orphan {
                let pkg = obj.pkg();
                let Some(version) = &pkg.version_installed else {
                    show_toast(state, "Reload packages to review orphan versions.");
                    return;
                };
                orphans.push(format!("{}-{version}", obj.name()));
            }
        }
    }
    if orphans.is_empty() {
        show_toast(state, "No orphaned packages to remove.");
        return;
    }
    orphans.sort();
    // Names travel on a whitespace-separated protocol line.
    if orphans.iter().any(|n| {
        n.is_empty() || n.starts_with('-') || n.chars().any(|c| c.is_whitespace() || c.is_control())
    }) {
        show_toast(
            state,
            "An orphaned package has an unusable name; nothing was removed.",
        );
        return;
    }

    let (dlg, outer) = crate::ui::dialog_util::modal_window(
        "Remove Orphaned Packages?",
        Some(state.window.upcast_ref()),
        true,
        (420, -1),
        10,
    );

    let n = orphans.len();
    let heading = gtk::Label::new(Some(&format!(
        "This removes {} package{} that nothing else depends on anymore:",
        n,
        if n == 1 { "" } else { "s" },
    )));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_max_content_height(360);
    scroll.set_vexpand(true);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    for name in &orphans {
        list.append(&crate::ui::dialog_util::text_list_row(name, false));
    }
    scroll.set_child(Some(&list));
    outer.append(&scroll);

    let (btn_box, cancel_btn) = crate::ui::dialog_util::cancel_button_row(4);
    let remove_btn = gtk::Button::with_label("Remove Orphans");
    remove_btn.add_css_class("destructive-action");
    btn_box.append(&remove_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| dlg.destroy());
    }
    {
        let state = state.clone();
        let dlg = dlg.clone();
        let approved = orphans.clone();
        remove_btn.connect_clicked(move |_| {
            dlg.destroy();
            // Remove exactly the packages listed in the dialog. A bare
            // orphan sweep would remove whatever is orphaned by the time it
            // runs; xbps-remove refuses a listed package that has since
            // gained a dependent.
            run_maintenance_command(
                &state,
                &format!(
                    "REMOVE_ORPHANS @EXPECT {}",
                    approved
                        .iter()
                        .map(|pkg| format!("{pkg}:remove"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                "Removing Orphaned Packages",
            );
        });
    }

    crate::ui::dialog_util::present_focused(&dlg, &cancel_btn);
}

/// `xbps-remove -F` after an explicit warning; never queued with marks.
pub(super) fn force_remove(state: &Rc<WindowState>, names: Vec<String>) {
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    let wanted: std::collections::HashSet<String> = names.into_iter().collect();
    let mut removable = Vec::new();
    let mut essential = Vec::new();
    let list = state.store.list();
    for index in 0..list.n_items() {
        if let Some(object) = crate::backend::package_store::package_obj_at(&list, index) {
            let pkg = object.pkg();
            if !wanted.contains(&pkg.name) || pkg.state == PkgState::NotInstalled {
                continue;
            }
            if pkg.essential {
                essential.push(pkg.name.clone());
            } else {
                removable.push(pkg.name.clone());
            }
        }
    }
    if !essential.is_empty() {
        show_toast(
            state,
            &format!(
                "Essential packages are never force-removed: {}",
                essential.join(", ")
            ),
        );
    }
    if removable.is_empty() {
        if essential.is_empty() {
            show_toast(
                state,
                "Select one or more installed packages in the list to force-remove them.",
            );
        }
        return;
    }
    removable.sort();
    let weak = Rc::downgrade(state);
    let command = format!("REMOVE_FORCE {}", removable.join(" "));
    crate::ui::remove_confirm::confirm_force_remove(
        Some(state.window.upcast_ref()),
        &state.store,
        removable,
        move |proceed| {
            if let Some(state) = weak.upgrade() {
                if proceed {
                    run_maintenance_command(&state, &command, "Force-Removing Packages");
                }
            }
        },
    );
}
