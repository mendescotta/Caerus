// SPDX-License-Identifier: GPL-3.0-or-later
//! The window that shows commands while they run, and their result.

mod log;
mod overview;
mod progress;
#[cfg(test)]
mod tests;

use crate::backend::session::Session;
use crate::backend::transaction::DisconnectReason;
use crate::ui::dialog_util::modal_window;
use gtk::prelude::*;
use log::LogView;
use overview::Overview;
use progress::ProgressSource;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
#[cfg(test)]
pub(crate) use tests::smoke_test_transaction_history;

thread_local! { static AUTO_CLOSE_ON_SUCCESS: Cell<bool> = const { Cell::new(false) }; }

pub(crate) fn set_auto_close_on_success(enabled: bool) {
    AUTO_CLOSE_ON_SUCCESS.set(enabled);
}

/// Shows the progress of `commands` and records the result. `done_cb` runs as
/// soon as they end, or after the window is closed if `done_after_close`.
fn run_inner(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    changes: String,
    done_cb: impl Fn(bool) + 'static,
    done_after_close: bool,
) {
    let (dlg, outer) = modal_window(title, parent, true, (620, -1), 12);
    let overview = Overview::new(commands, session.may_need_authorization());
    outer.append(&overview.card);
    outer.append(&overview.package_list);
    let log = Rc::new(LogView::new());
    outer.append(&log.scroll);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let close = gtk::Button::with_label("Close");
    close.set_sensitive(false);
    actions.append(&log.toggle);
    actions.append(&log.copy);
    actions.append(&close);
    outer.append(&actions);

    let busy = Rc::new(Cell::new(true));
    overview.pulse_while(&busy);
    let log_id = {
        let overview = overview.clone();
        let log = log.clone();
        let source = RefCell::new(ProgressSource::default());
        session.connect_log(Box::new(move |line| {
            if let Some(event) = source.borrow_mut().event(line) {
                overview.apply(event);
                if line.starts_with("EVENT ") {
                    return;
                }
            }
            log.push(line.strip_prefix("LOG ").unwrap_or(line));
        }))
    };
    let auth_failed = Rc::new(Cell::new(false));
    let disconnected_id = {
        let auth = auth_failed.clone();
        session.connect_disconnected(Box::new(move |reason| {
            if reason == DisconnectReason::AuthFailed {
                auth.set(true);
            }
        }))
    };
    let result_on_close = Rc::new(Cell::new(None));
    let done_cb = Rc::new(done_cb);
    connect_closing(&dlg, &close, &busy, &result_on_close, &done_cb);
    dlg.present();

    let session_cleanup = session.clone();
    let recorded_commands = commands.to_vec();
    session.run_batch(
        commands.to_vec(),
        Box::new(move |success| {
            busy.set(false);
            let details = changes + &overview.finish(success, auth_failed.get());
            // A restart notice keeps the dialog open: closing it would lose it.
            // It is shown after a failure too: earlier commands of the batch,
            // or the failed one before it stopped, may have replaced libraries.
            let notice = crate::ui::restart_card::build(&overview.restarts.borrow());
            if let Some(notice) = &notice {
                outer.insert_child_after(notice, Some(&overview.card));
            }
            close.set_sensitive(true);
            close.grab_focus();
            if !success {
                log.toggle.set_active(true);
            }
            crate::backend::history::record_detailed(
                &recorded_commands,
                success,
                &details,
                &log.finish(),
            );
            session_cleanup.disconnect_log(log_id);
            session_cleanup.disconnect_disconnected(disconnected_id);
            if done_after_close {
                result_on_close.set(Some(success));
            } else {
                done_cb(success);
            }
            if success && AUTO_CLOSE_ON_SUCCESS.get() && notice.is_none() {
                close.emit_clicked();
            }
        }),
    );
}

/// The window can only be closed once nothing is running. A result that
/// waits for that is reported after the window is gone.
fn connect_closing(
    dlg: &gtk::Window,
    close: &gtk::Button,
    busy: &Rc<Cell<bool>>,
    result_on_close: &Rc<Cell<Option<bool>>>,
    done_cb: &Rc<impl Fn(bool) + 'static>,
) {
    {
        let dlg = dlg.clone();
        let result_on_close = result_on_close.clone();
        let done_cb = done_cb.clone();
        close.connect_clicked(move |_| {
            dlg.destroy();
            if let Some(success) = result_on_close.take() {
                done_cb(success);
            }
        });
    }
    let busy = busy.clone();
    let result_on_close = result_on_close.clone();
    let done_cb = done_cb.clone();
    dlg.connect_close_request(move |_| {
        if busy.get() {
            return glib::Propagation::Stop;
        }
        if let Some(success) = result_on_close.take() {
            let done_cb = done_cb.clone();
            glib::idle_add_local_once(move || done_cb(success));
        }
        glib::Propagation::Proceed
    });
}

pub(crate) fn run_recorded(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    done_cb: impl Fn(bool) + 'static,
) {
    run_inner(
        parent,
        session,
        commands,
        title,
        String::new(),
        done_cb,
        false,
    );
}

/// Records the command result and its previewed changes when it finishes,
/// then calls `done_cb` after the progress window closes so another modal
/// can be opened safely.
pub(crate) fn run_recorded_until_closed(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    changes: String,
    done_cb: impl Fn(bool) + 'static,
) {
    run_inner(parent, session, commands, title, changes, done_cb, true);
}
