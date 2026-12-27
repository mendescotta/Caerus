// SPDX-License-Identifier: GPL-3.0-or-later

use super::busy::actions_blocked;
use super::WindowState;
use crate::backend::package::{PkgMark, PkgState};
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn show_toast(state: &Rc<WindowState>, msg: &str) {
    #[cfg(feature = "adwaita")]
    {
        state.toast_overlay.add_toast(adw::Toast::new(msg));
    }
    #[cfg(not(feature = "adwaita"))]
    {
        state.toasts.show(msg);
    }
}

pub(super) fn wire_session(state: &Rc<WindowState>) {
    let session = state.session.clone();
    let weak = Rc::downgrade(state);
    session.connect_disconnected(move |reason| {
        let Some(state) = weak.upgrade() else { return };
        match reason {
            crate::backend::transaction::DisconnectReason::Expected => {}
            crate::backend::transaction::DisconnectReason::Unexpected => {
                show_toast(
                    &state,
                    "Privileged helper disconnected — the next action will re-authenticate.",
                );
            }
            crate::backend::transaction::DisconnectReason::AuthFailed => {
                show_toast(
                    &state,
                    "Could not authenticate as root — is a polkit authentication agent \
                 running for this session? Most desktop environments start one \
                 automatically; a bare window manager setup may need one added to \
                 its startup (e.g. polkit-gnome, lxqt-policykit, polkit-mate).",
                );
            }
        }
    });
}

pub(super) fn update_status_bar(state: &Rc<WindowState>) {
    let list = state.store.list();
    let total = list.n_items();
    let mut installed = 0;
    let mut upgradable = 0;
    let mut held_back = 0;
    let mut marks = [0usize; 4];
    for index in 0..total {
        if let Some(object) = crate::backend::package_store::package_obj_at(&list, index) {
            let package = object.pkg();
            installed += u32::from(package.state != PkgState::NotInstalled);
            upgradable += u32::from(package.state == PkgState::Upgradable);
            held_back += usize::from(package.is_held_back());
            match package.mark {
                PkgMark::Install => marks[0] += 1,
                PkgMark::Upgrade => marks[1] += 1,
                PkgMark::Remove => marks[2] += 1,
                PkgMark::Purge => marks[3] += 1,
                PkgMark::None => {}
            }
        }
    }
    let marked = marks.iter().sum::<usize>() as u32;
    let page = state.workflows.stack.visible_child_name();
    let candidate_warning = state.store.candidate_warning();
    state
        .status_label
        .set_tooltip_text(candidate_warning.as_deref());
    if candidate_warning.is_some() {
        state
            .status_label
            .set_text("Repository inventory incomplete. Sync or reload to retry.");
    } else if page.as_deref() == Some("updates") {
        state.status_label.set_text(&format!(
            "{upgradable} updates available. {held_back} held back. {marked} marked."
        ));
    } else if page.as_deref() == Some("discover") {
        state.status_label.set_text(&format!(
            "Applications from enabled repositories. {marked} marked."
        ));
    } else if state.pkg_list.has_active_filters() {
        let (total, installed, not_installed) = state.pkg_list.visible_counts();
        state.status_label.set_text(&format!(
            "{total} shown — {installed} installed, {not_installed} not installed.  {marked} marked."
        ));
    } else {
        state.status_label.set_text(&format!(
            "{total} packages.  {installed} installed.  {upgradable} upgradable.  {marked} marked."
        ));
    }
    let [installs, upgrades, removes, purges] = marks;
    let summary = [
        (installs, "install"),
        (upgrades, "upgrade"),
        (removes + purges, "removal"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, noun)| format!("{count} {noun}{}", if count == 1 { "" } else { "s" }))
    .collect::<Vec<_>>()
    .join(" · ");
    state.pending_label.set_markup(&format!(
        "<b>{marked} pending change{}</b>\n<small>{summary}</small>",
        if marked == 1 { "" } else { "s" },
    ));
    state
        .pending_label
        .update_property(&[gtk::accessible::Property::Description(&summary)]);
    state.pending_bar.set_visible(marked > 0);
    if page.as_deref() == Some("discover") {
        state.workflows.discovery.refresh_marks();
    }
    update_apply_button(state, marked);
    update_mark_upgrades_button(state, upgradable);
}

fn update_apply_button(state: &Rc<WindowState>, marked: u32) {
    crate::ui::dialog_util::set_count(
        &state.header.apply_count_pill,
        (marked > 0).then_some(marked as usize),
    );
    state
        .header
        .btn_apply
        .set_sensitive(marked > 0 && !actions_blocked(state));
    state
        .header
        .btn_unmark_all
        .set_sensitive(marked > 0 && !actions_blocked(state));
}

fn update_mark_upgrades_button(state: &Rc<WindowState>, upgradable: u32) {
    state.header.btn_mark_upgrades.set_sensitive(
        upgradable > 0 && !actions_blocked(state) && state.store.allows_mark(PkgMark::Upgrade),
    );
}
