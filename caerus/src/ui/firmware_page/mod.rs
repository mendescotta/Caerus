// SPDX-License-Identifier: GPL-3.0-or-later
//! Firmware page: devices fwupd can update, with their available releases.
//! It only exists in the navigation once the system bus names fwupd (the
//! probe runs after startup, off the GTK thread's critical path), loads
//! lazily the first time it is shown, and follows the daemon's signals.
//! Installing and refreshing run `fwupdmgr` as the user (`firmware_cli`);
//! the privileged helper is not involved.

mod consent;
mod detail;
mod install;
mod layout;
mod list;
mod load;
mod refresh;
mod run;
#[cfg(test)]
mod tests;

use crate::backend::firmware::{DaemonProps, FwDevice, FwRelease, MetadataAge};
use crate::backend::firmware_dbus;
use crate::ui::widgets::EmptyState;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

const ICONS: [&str; 3] = [
    "firmware-symbolic",
    "computer-chip-symbolic",
    "application-x-firmware-symbolic",
];

/// The first of the candidate icons the theme has, else a generic one.
fn pick_icon(has: impl Fn(&str) -> bool) -> &'static str {
    ICONS
        .into_iter()
        .find(|name| has(name))
        .unwrap_or("computer-symbolic")
}

fn icon_name() -> &'static str {
    pick_icon(|name| {
        gtk::gdk::Display::default()
            .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name))
    })
}

fn wrapped_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Refresh,
    /// Working out what an update would touch, before the consent dialog.
    Check,
    Install,
}

/// Whether `fwupdmgr` exists, looked up off the GTK thread (a slow `PATH`
/// entry must not freeze the interface) and cached for the controls.
#[derive(Clone, Default, PartialEq, Eq)]
enum Tool {
    /// Not looked up yet: controls that need it stay disabled.
    #[default]
    Unknown,
    Missing,
    Found(PathBuf),
}

#[derive(Default)]
struct State {
    tool: Tool,
    generation: u64,
    proxy: Option<gio::DBusProxy>,
    devices: Vec<FwDevice>,
    releases: HashMap<String, Vec<FwRelease>>,
    release_errors: HashMap<String, String>,
    props: DaemonProps,
    age: Option<MetadataAge>,
    /// Refresh waits after a successful refresh (until the age is re-read).
    refresh_cooldown: bool,
    selected: Option<String>,
    busy: Option<Busy>,
    /// The daemon owned its bus name at the last look.
    owner_present: bool,
    /// The daemon vanished after we had seen it: installs stay disabled.
    service_stopped: bool,
    /// Recent `fwupdmgr` output lines.
    output: Vec<String>,
    loaded: bool,
    dirty: bool,
    reload_source: Option<glib::SourceId>,
    /// Device ids in list order, to map a selected row back to a device.
    row_ids: Vec<String>,
}

struct Inner {
    root: gtk::Box,
    available: Cell<bool>,
    on_available: RefCell<Option<Box<dyn Fn()>>>,
    stack: gtk::Stack,
    error: EmptyState,
    list: gtk::ListBox,
    rebuilding: Cell<bool>,
    detail: gtk::Box,
    battery_banner: gtk::Label,
    service_banner: gtk::Box,
    metadata_banner: gtk::Box,
    metadata_label: gtk::Label,
    refresh_button: gtk::Button,
    banner_refresh: gtk::Button,
    spinner: gtk::Spinner,
    status: gtk::Label,
    log_expander: gtk::Expander,
    log: gtk::TextBuffer,
    state: RefCell<State>,
}

#[derive(Clone)]
pub(crate) struct FirmwarePage {
    inner: Rc<Inner>,
}

impl FirmwarePage {
    pub(crate) fn new() -> Self {
        let built = layout::build();
        let inner = Rc::new(built.inner);
        inner.wire(&built.retry, &built.reconnect);
        inner.render_detail();
        Self { inner }
    }

    pub(crate) fn widget(&self) -> &gtk::Widget {
        self.inner.root.upcast_ref()
    }

    /// Whether an update is being written to a device right now.
    pub(crate) fn is_installing(&self) -> bool {
        self.inner.state.borrow().busy == Some(Busy::Install)
    }

    /// Calls `callback` once fwupd is known to be present (immediately if it
    /// already is). The page stays out of the navigation until then.
    pub(crate) fn connect_available(&self, callback: impl Fn() + 'static) {
        if self.inner.available.get() {
            callback();
        }
        *self.inner.on_available.borrow_mut() = Some(Box::new(callback));
    }

    /// Starts the one-off probe of the system bus (never starts fwupd).
    pub(crate) fn start_probe(&self) {
        let weak = Rc::downgrade(&self.inner);
        glib::idle_add_local_once(move || {
            glib::spawn_future_local(async move {
                // An unreachable bus or no fwupd: the page just never appears.
                match firmware_dbus::probe().await {
                    Ok(probe) if probe.listed => {}
                    Ok(probe) => {
                        if !probe.errors.is_empty() {
                            eprintln!(
                                "caerus: firmware page hidden, bus queries failed: {}",
                                probe.errors.join("; ")
                            );
                        }
                        return;
                    }
                    Err(message) => {
                        eprintln!("caerus: firmware page hidden, probe failed: {message}");
                        return;
                    }
                }
                if let Some(inner) = weak.upgrade() {
                    inner.available.set(true);
                    if let Some(callback) = &*inner.on_available.borrow() {
                        callback();
                    }
                }
            });
        });
    }
}

impl Inner {
    fn wire(self: &Rc<Self>, retry: &gtk::Button, reconnect: &gtk::Button) {
        let weak = Rc::downgrade(self);
        self.root.connect_map({
            let weak = weak.clone();
            move |_| {
                if let Some(this) = weak.upgrade() {
                    let first = !this.state.borrow().loaded;
                    if first && this.available.get() {
                        this.reload();
                    }
                }
            }
        });
        for button in [retry, reconnect] {
            let weak = weak.clone();
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_service_stopped(false);
                    this.reload();
                }
            });
        }
        for button in [&self.refresh_button, &self.banner_refresh] {
            let weak = weak.clone();
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.start_refresh();
                }
            });
        }
        self.list.connect_row_selected(move |_, row| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.rebuilding.get() {
                return;
            }
            let id = row.and_then(|row| {
                let index = usize::try_from(row.index()).ok()?;
                this.state.borrow().row_ids.get(index).cloned()
            });
            this.state.borrow_mut().selected = id;
            this.render_detail();
        });
    }
}
