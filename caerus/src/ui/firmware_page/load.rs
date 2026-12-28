// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading devices, releases and remotes from fwupd, and following its
//! signals.
use super::{icon_name, Inner, Tool};
use crate::backend::firmware::{
    fwupdmgr_from_env, metadata_age, owner_transition, FwDevice, FwRelease, FwRemote, ServiceEvent,
};
use crate::backend::firmware_dbus::{self, Change};
use crate::ui::dialog_util::run_async;
use gtk::prelude::*;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

const RELOAD_DEBOUNCE_MS: u64 = 800;

struct Loaded {
    devices: Vec<FwDevice>,
    releases: HashMap<String, Vec<FwRelease>>,
    release_errors: HashMap<String, String>,
    remotes: Vec<FwRemote>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Inner {
    pub(super) fn reload(self: &Rc<Self>) {
        let (generation, existing) = {
            let mut state = self.state.borrow_mut();
            state.generation += 1;
            state.dirty = false;
            (state.generation, state.proxy.clone())
        };
        if !self.state.borrow().loaded {
            self.stack.set_visible_child_name("loading");
        }
        self.update_busy_ui();
        self.resolve_tool();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = load(&weak, existing).await;
            if let Some(this) = weak.upgrade() {
                this.apply_load(generation, result);
            }
        });
    }

    /// Looks `fwupdmgr` up on a worker and publishes the answer to the
    /// controls.
    fn resolve_tool(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        run_async(fwupdmgr_from_env, move |found| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            // A worker that could not run leaves the tool unusable, not
            // unknown forever.
            this.state.borrow_mut().tool = match found {
                Ok(Some(path)) => Tool::Found(path),
                _ => Tool::Missing,
            };
            this.update_busy_ui();
            this.render_detail();
        });
    }

    /// Runs a reload for a device change that arrived while an operation
    /// was busy; nothing happens when none was deferred.
    pub(super) fn replay_deferred_change(self: &Rc<Self>) {
        let deferred = std::mem::take(&mut self.state.borrow_mut().dirty);
        if deferred {
            self.schedule_reload();
        }
    }

    fn schedule_reload(self: &Rc<Self>) {
        let mut state = self.state.borrow_mut();
        if state.busy.is_some() {
            // The finished operation reloads.
            state.dirty = true;
            return;
        }
        if let Some(source) = state.reload_source.take() {
            source.remove();
        }
        let weak = Rc::downgrade(self);
        state.reload_source = Some(glib::timeout_add_local_once(
            Duration::from_millis(RELOAD_DEBOUNCE_MS),
            move || {
                if let Some(this) = weak.upgrade() {
                    this.state.borrow_mut().reload_source = None;
                    this.reload();
                }
            },
        ));
    }

    fn install_proxy(self: &Rc<Self>, proxy: &gio::DBusProxy) -> gio::DBusProxy {
        let mut state = self.state.borrow_mut();
        if let Some(existing) = &state.proxy {
            return existing.clone();
        }
        state.proxy = Some(proxy.clone());
        let weak = Rc::downgrade(self);
        firmware_dbus::watch(proxy, move |change| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            match change {
                Change::Devices => this.schedule_reload(),
                Change::BusClosed => {
                    this.state.borrow_mut().proxy = None;
                    this.set_service_stopped(true);
                }
                Change::Owner(present) => this.on_owner_change(present),
                Change::Properties => {
                    let proxy = this.state.borrow().proxy.clone();
                    if let Some(proxy) = proxy {
                        this.state.borrow_mut().props = firmware_dbus::read_props(&proxy);
                    }
                    this.update_banners();
                    this.render_detail();
                }
            }
        });
        state.owner_present = firmware_dbus::has_owner(proxy);
        proxy.clone()
    }

    fn apply_load(self: &Rc<Self>, generation: u64, result: Result<Loaded, String>) {
        if self.state.borrow().generation != generation {
            return;
        }
        match result {
            Err(message) => {
                self.error.set(
                    icon_name(),
                    "Firmware service unavailable",
                    &format!("{message}\n\nfwupd could not be reached. Check that the fwupd service is installed and the system D-Bus is running."),
                );
                {
                    // A failed load may mean a dead connection: reconnect
                    // on the next attempt.
                    let mut state = self.state.borrow_mut();
                    state.loaded = false;
                    state.proxy = None;
                    state.owner_present = false;
                }
                self.stack.set_visible_child_name("error");
            }
            Ok(loaded) => {
                let now = now_secs();
                {
                    let mut state = self.state.borrow_mut();
                    let proxy = state.proxy.clone();
                    state.props = proxy
                        .map(|p| firmware_dbus::read_props(&p))
                        .unwrap_or_default();
                    state.age = Some(metadata_age(&loaded.remotes, now));
                    state.devices = loaded
                        .devices
                        .into_iter()
                        .filter(FwDevice::is_updatable)
                        .collect();
                    state.releases = loaded.releases;
                    state.release_errors = loaded.release_errors;
                    state.loaded = true;
                }
                self.rebuild_list();
                self.update_banners();
            }
        }
        self.update_busy_ui();
    }

    fn on_owner_change(self: &Rc<Self>, present: bool) {
        let event = {
            let mut state = self.state.borrow_mut();
            let event = owner_transition(state.owner_present, present);
            state.owner_present = present;
            event
        };
        match event {
            Some(ServiceEvent::Stopped) => self.set_service_stopped(true),
            // Only a restart after we reported it stopped needs a reload; the
            // first appearance is the daemon starting for our own call.
            Some(ServiceEvent::Started) if self.state.borrow().service_stopped => {
                self.set_service_stopped(false);
                self.reload();
            }
            Some(ServiceEvent::Started) | None => {}
        }
    }

    pub(super) fn set_service_stopped(self: &Rc<Self>, stopped: bool) {
        self.state.borrow_mut().service_stopped = stopped;
        self.service_banner.set_visible(stopped);
        self.update_busy_ui();
        self.render_detail();
    }
}

/// Connects (once), then reads devices, remotes and, for each updatable
/// device, its upgrades. A failed per-device upgrade lookup is recorded for
/// that device; the other steps fail the whole load.
async fn load(weak: &Weak<Inner>, existing: Option<gio::DBusProxy>) -> Result<Loaded, String> {
    let proxy = match existing {
        Some(proxy) => proxy,
        None => {
            let proxy = firmware_dbus::connect().await?;
            match weak.upgrade() {
                Some(this) => this.install_proxy(&proxy),
                None => return Err("closed".to_string()),
            }
        }
    };
    let devices = firmware_dbus::fetch_devices(&proxy).await?;
    // A failed lookup is an error with a retry, never an empty list (which
    // would claim that no download remote is enabled).
    let remotes = firmware_dbus::fetch_remotes(&proxy)
        .await
        .map_err(|e| format!("Could not read the firmware remotes: {e}"))?;
    let mut releases = HashMap::new();
    let mut release_errors = HashMap::new();
    for device in devices.iter().filter(|d| d.is_updatable()) {
        match firmware_dbus::fetch_upgrades(&proxy, &device.id).await {
            Ok(found) => {
                releases.insert(device.id.clone(), found);
            }
            Err(message) => {
                release_errors.insert(device.id.clone(), message);
            }
        }
    }
    Ok(Loaded {
        devices,
        releases,
        release_errors,
        remotes,
    })
}
