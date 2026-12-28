// SPDX-License-Identifier: GPL-3.0-or-later
//! Installing an update: what it would touch, the user's consent, a last
//! check, and whether it worked.
use super::{Busy, Inner};
use crate::backend::firmware::{
    composite_fde_sibling, install_args, revalidate_install, tail_lines, verify_install, Approved,
    FwDevice, FwRelease, InstallOutcome,
};
use crate::backend::firmware_dbus;
use gtk::prelude::*;
use std::rc::Rc;

impl Inner {
    /// Reads which other components the update's package would flash, then
    /// opens the consent dialog listing them. A composite device whose
    /// affected set cannot be determined is not offered for install.
    pub(super) fn prepare_install(
        self: &Rc<Self>,
        button: &gtk::Button,
        device: &FwDevice,
        release: &FwRelease,
    ) {
        let (proxy, busy, stopped) = {
            let state = self.state.borrow();
            (state.proxy.clone(), state.busy, state.service_stopped)
        };
        if busy.is_some() || stopped {
            return;
        }
        let Some(proxy) = proxy else {
            self.set_status("The firmware service is not connected.", true);
            return;
        };
        let parent = button.root().and_downcast::<gtk::Window>();
        self.state.borrow_mut().busy = Some(Busy::Check);
        self.set_status(
            "Checking which components this update applies to\u{2026}",
            false,
        );
        self.update_busy_ui();
        self.render_detail();
        let weak = Rc::downgrade(self);
        let (device, release) = (device.clone(), release.clone());
        glib::spawn_future_local(async move {
            let affected = async {
                let devices = firmware_dbus::fetch_devices(&proxy).await?;
                let composite_fde = composite_fde_sibling(&device, &devices);
                firmware_dbus::fetch_affected(&proxy, &devices, &device, &release)
                    .await
                    .map(|affected| (affected, composite_fde))
            }
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.state.borrow_mut().busy = None;
            // A device change that arrived during the check is replayed
            // once, whether or not the dialog is confirmed.
            this.replay_deferred_change();
            match affected {
                Ok((affected, composite_fde)) => {
                    this.set_status("", false);
                    this.update_busy_ui();
                    this.render_detail();
                    this.confirm_install(
                        parent.as_ref(),
                        Approved {
                            device,
                            release,
                            affected,
                            composite_fde,
                        },
                    );
                }
                Err(message) => {
                    this.set_status(&message, true);
                    this.update_busy_ui();
                    this.render_detail();
                }
            }
        });
    }

    /// Re-reads the daemon, checks the device still offers exactly the
    /// reviewed package and affects the same components, then runs
    /// `fwupdmgr install <id> <version>`.
    pub(super) fn start_install(self: &Rc<Self>, approved: &Approved) {
        let (proxy, busy, stopped) = {
            let state = self.state.borrow();
            (state.proxy.clone(), state.busy, state.service_stopped)
        };
        if busy.is_some() || stopped {
            self.set_status(
                if stopped {
                    "The firmware service stopped; reconnect to update."
                } else {
                    "Another firmware operation is running."
                },
                true,
            );
            return;
        }
        let Some(proxy) = proxy else {
            self.set_status("The firmware service is not connected.", true);
            return;
        };
        self.state.borrow_mut().busy = Some(Busy::Install);
        self.set_status("Checking that the update is still available\u{2026}", false);
        self.update_busy_ui();
        self.render_detail();
        let weak = Rc::downgrade(self);
        let approved = approved.clone();
        glib::spawn_future_local(async move {
            let checked = async {
                let devices = firmware_dbus::fetch_devices(&proxy).await?;
                let releases = firmware_dbus::fetch_upgrades(&proxy, &approved.device.id).await?;
                let props = firmware_dbus::read_props(&proxy);
                let fresh = devices.iter().find(|d| d.id == approved.device.id);
                let all_releases =
                    firmware_dbus::fetch_releases(&proxy, &approved.device.id).await?;
                // Siblings come from the fresh device, not the reviewed one.
                let affected = match fresh {
                    Some(fresh) => {
                        firmware_dbus::fetch_affected(&proxy, &devices, fresh, &approved.release)
                            .await?
                    }
                    None => Vec::new(),
                };
                let composite_fde =
                    fresh.is_some_and(|fresh| composite_fde_sibling(fresh, &devices));
                revalidate_install(
                    &approved,
                    fresh,
                    &releases,
                    &all_releases,
                    &affected,
                    composite_fde,
                    props,
                )?;
                // The state right before launching, to tell later whether an
                // update was staged by this run.
                Ok::<_, String>(fresh.cloned())
            }
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            let before = match checked {
                Ok(Some(before)) => before,
                Ok(None) => {
                    this.state.borrow_mut().busy = None;
                    this.set_status("The device is no longer listed by fwupd.", true);
                    this.reload();
                    return;
                }
                Err(message) => {
                    this.state.borrow_mut().busy = None;
                    this.set_status(&message, true);
                    this.reload();
                    return;
                }
            };
            let Some(args) = install_args(&approved.device.id, &approved.release.version) else {
                this.state.borrow_mut().busy = None;
                this.set_status("This update cannot be started from here.", true);
                this.update_busy_ui();
                this.render_detail();
                this.replay_deferred_change();
                return;
            };
            let name = approved.device.name.clone();
            let version = approved.release.version.clone();
            this.run_cli(
                &args,
                None,
                Busy::Install,
                &format!("Updating {name}\u{2026} do not turn off the computer."),
                Box::new(move |this, result| this.finish_install(&before, &version, result)),
            );
        });
    }

    /// After `fwupdmgr install` ended: on exit 0 the device is read again
    /// and success is only claimed if it now reports the approved version
    /// (or an update was visibly staged by this run).
    fn finish_install(
        self: &Rc<Self>,
        before: &FwDevice,
        approved_version: &str,
        result: Result<(), String>,
    ) {
        if let Err(message) = result {
            self.state.borrow_mut().busy = None;
            self.set_status(&message, true);
            self.reload();
            return;
        }
        self.set_status("Checking the result\u{2026}", false);
        let proxy = self.state.borrow().proxy.clone();
        let tail = tail_lines(&self.state.borrow().output, 3);
        let before = before.clone();
        let approved_version = approved_version.to_string();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let after = match &proxy {
                Some(proxy) => firmware_dbus::fetch_devices(proxy)
                    .await
                    .map(|devices| devices.into_iter().find(|d| d.id == before.id)),
                None => Err("the firmware service is not connected".to_string()),
            };
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.state.borrow_mut().busy = None;
            match after {
                Err(message) => this.set_status(
                    &format!("fwupdmgr finished, but the result could not be checked: {message}"),
                    true,
                ),
                Ok(after) => match verify_install(&before, after.as_ref(), &approved_version, &tail)
                {
                    InstallOutcome::Updated(version) => this.set_status(
                        &format!(
                            "{} was updated to version {version}. A restart may be needed to finish.",
                            before.name
                        ),
                        false,
                    ),
                    InstallOutcome::Pending => this.set_status(
                        &format!(
                            "The update for {} is staged and finishes after a restart.",
                            before.name
                        ),
                        false,
                    ),
                    InstallOutcome::DeviceGone => this.set_status(
                        &format!(
                            "fwupdmgr finished, but {} is no longer listed, so the result could \
                             not be verified. It may reconnect; check its version afterwards.",
                            before.name
                        ),
                        true,
                    ),
                    InstallOutcome::Unverified(message) | InstallOutcome::NotApplied(message) => {
                        this.set_status(&message, true);
                    }
                },
            }
            this.reload();
        });
    }
}
