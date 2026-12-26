// SPDX-License-Identifier: GPL-3.0-or-later

use super::apply_plan::{
    apply_steps, reviewed_command, ApplyDecision, ApplyEvent, ApplyFlow, ApplyKind,
};
use super::busy::{actions_blocked, set_action_busy};
use super::status::{show_toast, update_status_bar};
use super::WindowState;
use crate::backend::package::PkgMark;
use crate::backend::transaction_preview::PreviewOp;
use crate::ui::apply_confirm;
use crate::ui::apply_dialog;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

fn finish_apply(state: &Rc<WindowState>, flow: &Rc<RefCell<ApplyFlow>>, cancelled: bool) {
    let flow = flow.borrow();
    let message = if cancelled && flow.completed == 0 && flow.failed == 0 {
        "Apply cancelled. Marks are unchanged."
    } else if cancelled {
        "Apply stopped. Completed changes are saved; remaining marks need review."
    } else if flow.failed > 0 {
        "Some commands failed. Completed changes are saved; review remaining marks and logs."
    } else {
        "Changes applied."
    };
    set_action_busy(state, false);
    update_status_bar(state);
    show_toast(state, message);
}

fn run_next_apply_step(state: &Rc<WindowState>, flow: &Rc<RefCell<ApplyFlow>>) {
    let next_step = flow.borrow_mut().next_step();
    let Some(step) = next_step else {
        finish_apply(state, flow, false);
        return;
    };
    let ops = step.preview_ops();
    let state_for_preview = state.clone();
    let flow_for_preview = flow.clone();
    state.store.preview_transaction_async(ops, move |preview| {
        let state_for_confirm = state_for_preview.clone();
        let flow_for_confirm = flow_for_preview.clone();
        let command = reviewed_command(&step.command, preview.as_ref());
        let names_for_command = step.names.clone();
        let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
            String::new,
            crate::backend::transaction_preview::TransactionPreview::changes,
        );
        let (installs, upgrades, removes, purges): (&[String], &[String], &[String], &[String]) =
            match step.kind {
                ApplyKind::Install => (
                    &step.names[..step.install_count],
                    &step.names[step.install_count..],
                    &[],
                    &[],
                ),
                ApplyKind::Update => (&[], &step.names, &[], &[]),
                ApplyKind::Remove => (&[], &[], &step.names, &[]),
                ApplyKind::Purge => (&[], &[], &[], &step.names),
            };
        apply_confirm::confirm(
            Some(state_for_preview.window.upcast_ref()),
            installs,
            upgrades,
            removes,
            purges,
            preview,
            move |confirmed| {
                if !confirmed {
                    flow_for_confirm
                        .borrow_mut()
                        .record_event(ApplyEvent::ConfirmationCancelled);
                    finish_apply(&state_for_confirm, &flow_for_confirm, true);
                    return;
                }
                let state_after_command = state_for_confirm.clone();
                let flow_after_command = flow_for_confirm.clone();
                let names = names_for_command.clone();
                apply_dialog::run_recorded_until_closed(
                    Some(state_for_confirm.window.upcast_ref()),
                    &state_for_confirm.session_dyn,
                    std::slice::from_ref(&command),
                    "Applying Changes",
                    changes.clone(),
                    move |success| {
                        let decision = flow_after_command.borrow_mut().record_event(if success {
                            ApplyEvent::CommandSucceeded
                        } else {
                            ApplyEvent::CommandFailed
                        });
                        if success {
                            let names: std::collections::HashSet<_> =
                                names.iter().cloned().collect();
                            state_after_command.store.set_marks(&names, PkgMark::None);
                        }
                        let state_after_reload = state_after_command.clone();
                        let flow_after_reload = flow_after_command.clone();
                        state_after_command.store.load_async_with_result(
                            move |result| match result {
                                Ok(()) => match decision {
                                    ApplyDecision::Continue => {
                                        run_next_apply_step(
                                            &state_after_reload,
                                            &flow_after_reload,
                                        );
                                    }
                                    ApplyDecision::Stop => {
                                        finish_apply(
                                            &state_after_reload,
                                            &flow_after_reload,
                                            false,
                                        );
                                    }
                                },
                                Err(err) => {
                                    finish_apply(&state_after_reload, &flow_after_reload, true);
                                    show_toast(
                                        &state_after_reload,
                                        &format!("Could not reload package state: {err}"),
                                    );
                                }
                            },
                        );
                    },
                );
            },
        );
    });
}

pub(super) fn on_apply_clicked(state: &Rc<WindowState>) {
    if actions_blocked(state) {
        return;
    }
    let installs = state.store.marked_names(PkgMark::Install);
    let upgrades = state.store.marked_names(PkgMark::Upgrade);
    let removes = state.store.marked_names(PkgMark::Remove);
    let purges = state.store.marked_names(PkgMark::Purge);

    let steps = apply_steps(installs, upgrades, removes, purges);
    if steps.is_empty() {
        return;
    }
    set_action_busy(state, true);
    let flow = Rc::new(RefCell::new(ApplyFlow {
        steps,
        completed: 0,
        failed: 0,
        stopped: false,
    }));
    run_next_apply_step(state, &flow);
}

pub(super) fn on_reinstall_requested(state: &Rc<WindowState>, pkgname: &str) {
    if actions_blocked(state) {
        return;
    }
    set_action_busy(state, true);
    let state = state.clone();
    let name = pkgname.to_string();
    state.store.clone().preview_transaction_async(
        vec![PreviewOp::Reinstall(name.clone())],
        move |preview| {
            let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
                String::new,
                crate::backend::transaction_preview::TransactionPreview::changes,
            );
            let state_for_confirm = state.clone();
            let command = reviewed_command(&format!("REINSTALL {name}"), preview.as_ref());
            apply_confirm::confirm(
                Some(state.window.upcast_ref()),
                std::slice::from_ref(&name),
                &[],
                &[],
                &[],
                preview,
                move |confirmed| {
                    if !confirmed {
                        set_action_busy(&state_for_confirm, false);
                        update_status_bar(&state_for_confirm);
                        return;
                    }
                    let state_after_command = state_for_confirm.clone();
                    apply_dialog::run_recorded_until_closed(
                        Some(state_for_confirm.window.upcast_ref()),
                        &state_for_confirm.session_dyn,
                        std::slice::from_ref(&command),
                        "Reinstalling Package",
                        changes.clone(),
                        move |_success| {
                            let state_after_reload = state_after_command.clone();
                            state_after_command
                                .store
                                .load_async_with_result(move |result| {
                                    set_action_busy(&state_after_reload, false);
                                    update_status_bar(&state_after_reload);
                                    if let Err(err) = result {
                                        show_toast(
                                            &state_after_reload,
                                            &format!("Could not reload package state: {err}"),
                                        );
                                    }
                                });
                        },
                    );
                },
            );
        },
    );
}
