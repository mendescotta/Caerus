// SPDX-License-Identifier: GPL-3.0-or-later
//! Running `flatpak` for the user or the system installation.
use crate::backend::flatpak_session::{FlatpakScope, FlatpakSession};
use crate::backend::session::Session;
use crate::ui::apply_dialog;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Resolves the session to use for the current scope. User scope always
/// gets a fresh, unprivileged `FlatpakSession` (no persistent process, per
/// its own doc comment); system scope reuses the app's shared privileged
/// session, which now recognizes the FLATPAK_* verbs caerus-helper added.
pub(super) fn session_for_scope(
    scope: FlatpakScope,
    system_session: &Rc<dyn Session>,
) -> Rc<dyn Session> {
    match scope {
        FlatpakScope::User => Rc::new(FlatpakSession::new(FlatpakScope::User)),
        FlatpakScope::System => system_session.clone(),
    }
}

/// A linked pair of toggle buttons for picking user vs. system scope,
/// shared (by construction, not just by value) between Discover
/// and the remote manager dialog via the same `Rc<Cell<FlatpakScope>>`.
pub(crate) fn scope_toggle_row(
    scope: &Rc<Cell<FlatpakScope>>,
    on_toggle: impl Fn(FlatpakScope) + 'static,
) -> (gtk::Box, gtk::ToggleButton, gtk::ToggleButton) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    let user_btn = gtk::ToggleButton::with_label("User");
    let system_btn = gtk::ToggleButton::with_label("System");
    // A GTK radio group, not independent toggles: it's GTK itself that
    // keeps exactly one of the two active, including refusing to let the
    // active button be clicked off. Manually mirroring that with
    // `set_active(false)` calls inside each `connect_toggled` handler let
    // the user turn both buttons off (clicking the already-active one
    // toggles it off, and the guard below only acts `if btn.is_active()`),
    // leaving the scope `Cell` out of sync with what the UI showed.
    system_btn.set_group(Some(&user_btn));
    user_btn.set_active(scope.get() == FlatpakScope::User);
    system_btn.set_active(scope.get() == FlatpakScope::System);

    let on_toggle: Rc<dyn Fn(FlatpakScope)> = Rc::new(on_toggle);
    {
        let scope = scope.clone();
        let on_toggle = on_toggle.clone();
        user_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::User);
                on_toggle(FlatpakScope::User);
            }
        });
    }
    {
        let scope = scope.clone();
        system_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::System);
                on_toggle(FlatpakScope::System);
            }
        });
    }
    row.append(&user_btn);
    row.append(&system_btn);
    (row, user_btn, system_btn)
}

struct GuardHooks {
    try_begin: Box<dyn Fn() -> bool>,
    end: Box<dyn Fn()>,
}

/// Serializes system-scope Flatpak actions with the window's own package
/// actions. Both run through the one shared privileged session, so a
/// Flatpak action started during a sync (even the silent launch sync) or a
/// transaction would queue behind it while its progress dialog showed the
/// other job's output. The window installs hooks that refuse to start
/// while it is busy and mark it busy while a system action runs.
/// User-scope actions use their own unprivileged session and skip this.
#[derive(Clone, Default)]
pub(crate) struct SystemActionGuard {
    hooks: Rc<RefCell<Option<GuardHooks>>>,
}

impl SystemActionGuard {
    /// `try_begin` returns whether an action may start now (and, if so,
    /// marks the window busy); `end` clears that busy state.
    pub(crate) fn install(&self, try_begin: impl Fn() -> bool + 'static, end: impl Fn() + 'static) {
        self.hooks.replace(Some(GuardHooks {
            try_begin: Box::new(try_begin),
            end: Box::new(end),
        }));
    }

    pub(super) fn begin(&self) -> bool {
        self.hooks
            .borrow()
            .as_ref()
            .is_none_or(|hooks| (hooks.try_begin)())
    }

    pub(super) fn end(&self) {
        if let Some(hooks) = self.hooks.borrow().as_ref() {
            (hooks.end)();
        }
    }
}

/// Runs Flatpak `commands` in `scope` with a progress dialog. System scope
/// goes through `guard` first and does nothing if the window is busy.
pub(crate) fn run_flatpak(
    parent: Option<&gtk::Window>,
    scope: FlatpakScope,
    system_session: &Rc<dyn Session>,
    guard: &SystemActionGuard,
    commands: &[String],
    title: &str,
    done: impl Fn(bool) + 'static,
) {
    let system = scope == FlatpakScope::System;
    if system && !guard.begin() {
        return;
    }
    let session = session_for_scope(scope, system_session);
    let guard = guard.clone();
    let ended = Cell::new(false);
    apply_dialog::run_recorded(parent, &session, commands, title, move |success| {
        if system && !ended.replace(true) {
            guard.end();
        }
        done(success);
    });
}
