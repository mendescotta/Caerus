// SPDX-License-Identifier: GPL-3.0-or-later

use super::apply::on_reinstall_requested;
use super::busy::{actions_blocked, BLOCKED_MESSAGE};
use super::loading::do_reload;
use super::removal::{force_remove, on_remove_orphans_clicked};
use super::status::show_toast;
use super::upgrade::on_full_upgrade_clicked;
use super::WindowState;
use crate::ui::apply_dialog;
use gtk::prelude::*;
use std::rc::Rc;

pub(super) fn wire_details(state: &Rc<WindowState>) {
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_hold_requested(move |pkgname, want_hold| {
            let Some(state) = weak.upgrade() else { return };
            on_hold_requested(&state, &pkgname, want_hold);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_reinstall_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            on_reinstall_requested(&state, &pkgname);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_reconfigure_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            run_maintenance_command(
                &state,
                &format!("RECONFIGURE {pkgname}"),
                "Reconfiguring Package",
            );
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_download_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            run_maintenance_command(
                &state,
                &format!("DOWNLOAD {pkgname}"),
                "Downloading Package",
            );
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_repolock_requested(move |pkgname, want_locked| {
            let Some(state) = weak.upgrade() else { return };
            let cmd = if want_locked {
                format!("REPOLOCK {pkgname}")
            } else {
                format!("REPOUNLOCK {pkgname}")
            };
            let title = if want_locked {
                "Repo-Locking Package"
            } else {
                "Releasing Repo-Lock"
            };
            run_maintenance_command(&state, &cmd, title);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_automatic_requested(move |pkgname, want_automatic| {
            let Some(state) = weak.upgrade() else { return };
            let cmd = if want_automatic {
                format!("MARKAUTO {pkgname}")
            } else {
                format!("MARKMANUAL {pkgname}")
            };
            let title = if want_automatic {
                "Marking Automatic"
            } else {
                "Marking Manual"
            };
            run_maintenance_command(&state, &cmd, title);
        });
    }
}

fn on_hold_requested(state: &Rc<WindowState>, pkgname: &str, want_hold: bool) {
    let cmd = if want_hold {
        format!("HOLD {pkgname}")
    } else {
        format!("UNHOLD {pkgname}")
    };
    let title = if want_hold {
        "Holding Package"
    } else {
        "Releasing Hold"
    };
    run_maintenance_command(state, &cmd, title);
}

pub(super) fn wire_actions(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    state.sidebar.connect_action(move |action| {
        let Some(state) = weak.upgrade() else { return };
        dispatch_action(&state, action);
    });
}

pub(super) fn dispatch_action(
    state: &Rc<WindowState>,
    action: crate::ui::filter_sidebar::SidebarAction,
) {
    use crate::ui::filter_sidebar::SidebarAction;
    if state.action_busy.get() {
        return;
    }
    match action {
        SidebarAction::FullUpgrade => on_full_upgrade_clicked(state),
        SidebarAction::RemoveOrphans => on_remove_orphans_clicked(state),
        SidebarAction::ForceRemove => {
            let names = state
                .pkg_list
                .selected()
                .into_iter()
                .map(|pkg| pkg.name)
                .collect();
            force_remove(state, names);
        }
        SidebarAction::CleanCache => {
            run_maintenance_command(state, "CLEANCACHE", "Cleaning Package Cache");
        }
        SidebarAction::VerifyDb => {
            run_maintenance_command(state, "VERIFY", "Verifying Package Database");
        }
        SidebarAction::Reconfigure => on_reconfigure_all_clicked(state),
        SidebarAction::PurgeKernels => {
            crate::ui::vkpurge_dialog::show(Some(state.window.upcast_ref()), &state.session_dyn);
        }
        SidebarAction::FindOwner => {
            crate::ui::file_owner_dialog::show(Some(state.window.upcast_ref()));
        }
        SidebarAction::Alternatives => {
            crate::ui::alternatives_dialog::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
            );
        }
        SidebarAction::History => {
            crate::ui::history_dialog::show(Some(state.window.upcast_ref()));
        }
        SidebarAction::ConfigFiles => {
            crate::ui::config_files_dialog::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
            );
        }
        SidebarAction::ManageRepos => {
            let state_for_reload = state.clone();
            crate::ui::repo_manager::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
                move || do_reload(&state_for_reload),
            );
        }
    }
}

fn on_reconfigure_all_clicked(state: &Rc<WindowState>) {
    let ask = crate::ui::dialog_util::Confirm {
        title: "Reconfigure All Packages?",
        body: &[crate::ui::dialog_util::Line::Text(
            "This force-reruns the post-install configuration script of every \
             installed package (xbps-reconfigure -fa). It's useful after an \
             interrupted transaction or a libc upgrade, but can take a while \
             on a large system.",
        )],
        action: "Reconfigure All",
        destructive: false,
    };
    let window = state.window.clone();
    let state = state.clone();
    crate::ui::dialog_util::confirm(Some(window.upcast_ref()), &ask, move |confirmed| {
        if confirmed {
            run_maintenance_command(&state, "RECONFIGURE_ALL", "Reconfiguring All Packages");
        }
    });
}

pub(super) fn run_maintenance_command(state: &Rc<WindowState>, cmd: &str, title: &str) {
    // Every privileged one-off command passes here, from the sidebar, the
    // details pane and confirmation dialogs alike.
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    if cmd.starts_with("DOWNLOAD ") {
        if let Some(warning) = state.store.candidate_warning() {
            show_toast(state, &warning);
            return;
        }
    }
    let state2 = state.clone();
    apply_dialog::run_recorded(
        Some(state.window.upcast_ref()),
        &state.session_dyn,
        &[cmd.to_string()],
        title,
        move |success| {
            show_toast(
                &state2,
                if success {
                    "Done. Reloading\u{2026}"
                } else {
                    "Failed — see log. Reloading\u{2026}"
                },
            );
            do_reload(&state2);
        },
    );
}
