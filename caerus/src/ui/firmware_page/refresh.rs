// SPDX-License-Identifier: GPL-3.0-or-later
//! Downloading new firmware metadata.
use super::{Busy, Inner};
use crate::backend::firmware::{
    advanced_remotes, refresh_args, refresh_outcome, refresh_plan, FwRemote, RefreshKind,
    RefreshPlan,
};
use crate::backend::firmware_dbus;
use std::rc::Rc;
use std::time::Duration;

/// Longest a metadata download may take before it is stopped. Installs have
/// no limit: interrupting a firmware write is worse than waiting.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long Refresh stays disabled after a successful refresh.
const REFRESH_COOLDOWN: Duration = Duration::from_secs(60);

impl Inner {
    pub(super) fn start_refresh(self: &Rc<Self>) {
        let (proxy, plan) = {
            let state = self.state.borrow();
            if state.busy.is_some() || state.service_stopped {
                return;
            }
            (
                state.proxy.clone(),
                refresh_plan(state.age.as_ref(), state.refresh_cooldown),
            )
        };
        let RefreshPlan::Run { force } = plan else {
            return;
        };
        let Some(proxy) = proxy else {
            self.set_status("The firmware service is not connected.", true);
            return;
        };
        // Reserve the operation while the remotes are read, then run.
        self.state.borrow_mut().busy = Some(Busy::Refresh);
        self.update_busy_ui();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let before = firmware_dbus::fetch_remotes(&proxy).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            let before = match before {
                Ok(before) => before,
                Err(message) => {
                    this.state.borrow_mut().busy = None;
                    this.set_status(
                        &format!("Could not read the firmware remotes: {message}"),
                        true,
                    );
                    this.update_busy_ui();
                    this.replay_deferred_change();
                    return;
                }
            };
            this.run_cli(
                &refresh_args(force),
                Some(REFRESH_TIMEOUT),
                Busy::Refresh,
                "Refreshing firmware metadata\u{2026}",
                Box::new(move |this, result| this.finish_refresh(proxy, before, force, result)),
            );
        });
    }

    /// After `fwupdmgr refresh`: it only counts as a refresh if a remote's
    /// metadata time advanced. `was_stale` is whether `--force` was used.
    fn finish_refresh(
        self: &Rc<Self>,
        proxy: gio::DBusProxy,
        before: Vec<FwRemote>,
        was_stale: bool,
        result: Result<(), String>,
    ) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let after = firmware_dbus::fetch_remotes(&proxy).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.state.borrow_mut().busy = None;
            match after {
                Err(message) => match result {
                    Err(failure) => this.set_status(&failure, true),
                    Ok(()) => this.set_status(
                        &format!(
                            "fwupdmgr finished, but the result could not be checked: {message}"
                        ),
                        true,
                    ),
                },
                Ok(after) => {
                    let advanced = advanced_remotes(&before, &after);
                    let (text, kind) = refresh_outcome(&advanced, was_stale, &result);
                    this.set_status(&text, kind == RefreshKind::Failed);
                    if kind == RefreshKind::Refreshed {
                        this.start_refresh_cooldown();
                    }
                }
            }
            // Re-read devices, versions and the metadata age.
            this.reload();
        });
    }

    fn start_refresh_cooldown(self: &Rc<Self>) {
        self.state.borrow_mut().refresh_cooldown = true;
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(REFRESH_COOLDOWN, move || {
            if let Some(this) = weak.upgrade() {
                this.state.borrow_mut().refresh_cooldown = false;
                this.update_busy_ui();
            }
        });
    }
}
