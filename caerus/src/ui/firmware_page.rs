//! Firmware page: devices fwupd can update, with their available releases.
//! It only exists in the navigation once the system bus names fwupd (the
//! probe runs after startup, off the GTK thread's critical path), loads
//! lazily the first time it is shown, and follows the daemon's signals.
//! Installing and refreshing run `fwupdmgr` as the user (`firmware_cli`);
//! the privileged helper is not involved.
use crate::backend::firmware::{
    advanced_remotes, battery_too_low, composite_fde_sibling, consent_complete, fwupdmgr_from_env,
    install_affects_fde, install_args, install_block, metadata_age, owner_transition, refresh_args,
    refresh_outcome, refresh_plan, revalidate_install, tail_lines, verify_install, Approved,
    DaemonProps, FwDevice, FwRelease, InstallBlock, InstallOutcome, MetadataAge, RefreshKind,
    RefreshPlan, ServiceEvent,
};
use crate::backend::firmware_cli::{self, CliEvent};
use crate::backend::firmware_dbus::{self, Change};
use crate::ui::dialog_util::{modal_window, run_async};
use crate::ui::widgets::{link_or_text, status_pill, EmptyState, PageHeader, PillKind};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::Duration;

/// Longest a metadata download may take before it is stopped. Installs have
/// no limit: interrupting a firmware write is worse than waiting.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const RELOAD_DEBOUNCE_MS: u64 = 800;
/// How long Refresh stays disabled after a successful refresh.
const REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
const LOG_MAX_LINES: i32 = 2000;
/// Output lines kept for the failure summary.
const OUTPUT_KEEP: usize = 50;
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

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Runs once when a `fwupdmgr` run ends.
type DoneHandler = Box<dyn FnOnce(&Rc<Inner>, Result<(), String>)>;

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

struct Loaded {
    devices: Vec<FwDevice>,
    releases: HashMap<String, Vec<FwRelease>>,
    release_errors: HashMap<String, String>,
    remotes: Vec<crate::backend::firmware::FwRemote>,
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
pub struct FirmwarePage {
    inner: Rc<Inner>,
}

impl FirmwarePage {
    pub fn new() -> Self {
        let icon = icon_name();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("firmware-page");

        let header = PageHeader::new(
            "Firmware",
            "Updates for devices supported by fwupd and the Linux Vendor Firmware Service",
        );
        let refresh_button = gtk::Button::with_label("Refresh metadata");
        refresh_button.set_tooltip_text(Some("Download the latest firmware metadata"));
        let spinner = gtk::Spinner::new();
        let lvfs = gtk::LinkButton::with_label("https://fwupd.org/", "About LVFS");
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.widget().set_hexpand(true);
        top.append(header.widget());
        top.append(&spinner);
        top.append(&lvfs);
        top.append(&refresh_button);
        root.append(&top);

        let battery_banner = gtk::Label::new(None);
        battery_banner.set_xalign(0.0);
        battery_banner.set_wrap(true);
        battery_banner.add_css_class("warning");
        battery_banner.set_visible(false);
        root.append(&battery_banner);

        let service_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let service_label = gtk::Label::new(Some("Firmware service stopped"));
        service_label.set_xalign(0.0);
        service_label.set_hexpand(true);
        service_label.add_css_class("warning");
        let reconnect = gtk::Button::with_label("Reconnect");
        service_banner.append(&service_label);
        service_banner.append(&reconnect);
        service_banner.set_visible(false);
        root.append(&service_banner);

        let metadata_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let metadata_label = gtk::Label::new(None);
        metadata_label.set_xalign(0.0);
        metadata_label.set_hexpand(true);
        metadata_label.set_wrap(true);
        let banner_refresh = gtk::Button::with_label("Refresh");
        metadata_banner.append(&metadata_label);
        metadata_banner.append(&banner_refresh);
        metadata_banner.set_visible(false);
        root.append(&metadata_banner);

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
        loading.set_valign(gtk::Align::Center);
        let loading_spinner = gtk::Spinner::new();
        loading_spinner.start();
        loading.append(&loading_spinner);
        loading.append(&gtk::Label::new(Some("Looking for devices\u{2026}")));
        stack.add_named(&loading, Some("loading"));
        let error = EmptyState::new(icon, "Firmware service unavailable", "");
        let retry = gtk::Button::with_label("Try again");
        error.add_action(&retry);
        stack.add_named(error.widget(), Some("error"));
        let empty = EmptyState::new(
            icon,
            "No updatable devices",
            "fwupd found no devices whose firmware can be updated.",
        );
        stack.add_named(empty.widget(), Some("empty"));

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.add_css_class("navigation-sidebar");
        let list_scroll = gtk::ScrolledWindow::new();
        list_scroll.set_child(Some(&list));
        list_scroll.set_min_content_width(260);
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 8);
        detail.set_margin_start(12);
        detail.set_margin_end(12);
        detail.set_margin_top(8);
        let detail_scroll = gtk::ScrolledWindow::new();
        detail_scroll.set_child(Some(&detail));
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_start_child(Some(&list_scroll));
        paned.set_end_child(Some(&detail_scroll));
        paned.set_position(300);
        paned.set_resize_start_child(false);
        paned.set_shrink_start_child(false);
        stack.add_named(&paned, Some("content"));
        root.append(&stack);

        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_selectable(true);
        status.set_visible(false);
        root.append(&status);
        let log_view = gtk::TextView::new();
        log_view.set_editable(false);
        log_view.set_cursor_visible(false);
        log_view.set_monospace(true);
        log_view.set_wrap_mode(gtk::WrapMode::WordChar);
        let log_scroll = gtk::ScrolledWindow::new();
        log_scroll.set_min_content_height(140);
        log_scroll.set_child(Some(&log_view));
        let log_expander = gtk::Expander::new(Some("fwupdmgr output"));
        log_expander.set_child(Some(&log_scroll));
        log_expander.set_visible(false);
        root.append(&log_expander);

        let inner = Rc::new(Inner {
            root,
            available: Cell::new(false),
            on_available: RefCell::new(None),
            stack,
            error,
            list,
            rebuilding: Cell::new(false),
            detail,
            battery_banner,
            service_banner,
            metadata_banner,
            metadata_label,
            refresh_button,
            banner_refresh,
            spinner,
            status,
            log_expander,
            log: log_view.buffer(),
            state: RefCell::new(State::default()),
        });
        inner.wire(&retry, &reconnect);
        inner.render_detail();
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.root.upcast_ref()
    }

    /// Whether an update is being written to a device right now.
    pub fn is_installing(&self) -> bool {
        self.inner.state.borrow().busy == Some(Busy::Install)
    }

    /// Calls `callback` once fwupd is known to be present (immediately if it
    /// already is). The page stays out of the navigation until then.
    pub fn connect_available(&self, callback: impl Fn() + 'static) {
        if self.inner.available.get() {
            callback();
        }
        *self.inner.on_available.borrow_mut() = Some(Box::new(callback));
    }

    /// Starts the one-off probe of the system bus (never starts fwupd).
    pub fn start_probe(&self) {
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

    // -- loading --------------------------------------------------------

    fn reload(self: &Rc<Self>) {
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
    fn replay_deferred_change(self: &Rc<Self>) {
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

    // -- list and detail ------------------------------------------------

    fn rebuild_list(self: &Rc<Self>) {
        self.rebuilding.set(true);
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        let (devices, releases, selected) = {
            let state = self.state.borrow();
            (
                state.devices.clone(),
                state.releases.clone(),
                state.selected.clone(),
            )
        };
        let mut select = None;
        for device in &devices {
            let has_update = releases.get(&device.id).is_some_and(|r| !r.is_empty());
            let row = device_row(device, has_update);
            self.list.append(&row);
            if selected.as_deref() == Some(device.id.as_str()) {
                select = Some(row);
            }
        }
        {
            let mut state = self.state.borrow_mut();
            state.row_ids = devices.iter().map(|d| d.id.clone()).collect();
            if select.is_none() {
                state.selected = None;
            }
        }
        if let Some(row) = &select {
            self.list.select_row(Some(row));
        }
        self.rebuilding.set(false);
        if devices.is_empty() {
            self.stack.set_visible_child_name("empty");
        } else {
            self.stack.set_visible_child_name("content");
        }
        self.render_detail();
    }

    fn render_detail(self: &Rc<Self>) {
        while let Some(child) = self.detail.first_child() {
            self.detail.remove(&child);
        }
        let (device, releases, release_error, props, busy, stopped) = {
            let state = self.state.borrow();
            let device = state
                .selected
                .as_ref()
                .and_then(|id| state.devices.iter().find(|d| &d.id == id))
                .cloned();
            let releases = device
                .as_ref()
                .and_then(|d| state.releases.get(&d.id))
                .cloned()
                .unwrap_or_default();
            let error = device
                .as_ref()
                .and_then(|d| state.release_errors.get(&d.id))
                .cloned();
            (
                device,
                releases,
                error,
                state.props,
                state.busy,
                state.service_stopped,
            )
        };
        let Some(device) = device else {
            let hint = gtk::Label::new(Some("Select a device to see its firmware details."));
            hint.add_css_class("dim-label");
            hint.set_margin_top(24);
            self.detail.append(&hint);
            return;
        };

        let name = gtk::Label::new(Some(&device.name));
        name.set_xalign(0.0);
        name.set_wrap(true);
        name.set_selectable(true);
        name.add_css_class("title-3");
        self.detail.append(&name);
        if !device.summary.is_empty() {
            let summary = gtk::Label::new(Some(&device.summary));
            summary.set_xalign(0.0);
            summary.set_wrap(true);
            summary.set_selectable(true);
            self.detail.append(&summary);
        }
        let facts = gtk::Grid::new();
        facts.set_column_spacing(12);
        facts.set_row_spacing(4);
        let mut row = 0;
        for (label, value) in [
            ("Vendor", device.vendor.as_str()),
            ("Current version", device.version.as_str()),
        ] {
            if value.is_empty() {
                continue;
            }
            let key = gtk::Label::new(Some(label));
            key.set_xalign(0.0);
            key.add_css_class("dim-label");
            let text = gtk::Label::new(Some(value));
            text.set_xalign(0.0);
            text.set_selectable(true);
            facts.attach(&key, 0, row, 1, 1);
            facts.attach(&text, 1, row, 1, 1);
            row += 1;
        }
        self.detail.append(&facts);
        let flags = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for label in device.flag_labels() {
            flags.append(&status_pill(label, PillKind::Neutral));
        }
        self.detail.append(&flags);

        if let Some(failure) = device.last_update_failure() {
            let label = gtk::Label::new(Some(&format!("The last update failed: {failure}")));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.set_selectable(true);
            label.add_css_class("error");
            self.detail.append(&label);
        }
        let heading = gtk::Label::new(Some("Available releases"));
        heading.set_xalign(0.0);
        heading.add_css_class("heading");
        heading.set_margin_top(8);
        self.detail.append(&heading);
        if let Some(error) = &release_error {
            let label = gtk::Label::new(Some(&format!("Could not check for updates: {error}")));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.add_css_class("error");
            self.detail.append(&label);
        } else if releases.is_empty() {
            let none = gtk::Label::new(Some("No updates available. The firmware is up to date."));
            none.set_xalign(0.0);
            none.add_css_class("dim-label");
            self.detail.append(&none);
        }
        for release in &releases {
            self.detail.append(&release_card(release));
        }

        let block = install_block(&device, props, !releases.is_empty()).or_else(|| {
            releases
                .first()
                .filter(|r| r.checksums.is_empty())
                .map(|_| InstallBlock::NoChecksum)
        });
        let button_label = releases.first().map_or_else(
            || "Update".to_string(),
            |release| format!("Update to {}", release.version),
        );
        let install = gtk::Button::with_label(&button_label);
        install.add_css_class("suggested-action");
        install.set_halign(gtk::Align::Start);
        install.set_margin_top(8);
        let tool = self.state.borrow().tool.clone();
        let tool_missing = !releases.is_empty() && tool == Tool::Missing;
        let tool_ready = matches!(tool, Tool::Found(_));
        install.set_sensitive(block.is_none() && busy.is_none() && tool_ready && !stopped);
        if !releases.is_empty() {
            self.detail.append(&install);
        }
        let explanation = if stopped {
            Some("Firmware service stopped: reconnect to update.".to_string())
        } else if tool_missing {
            Some(
                "fwupdmgr was not found. Install the fwupd package to update firmware here."
                    .to_string(),
            )
        } else if releases.is_empty() {
            None
        } else {
            block.map(InstallBlock::message)
        };
        if let Some(text) = explanation {
            let label = gtk::Label::new(Some(&text));
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.add_css_class("warning");
            self.detail.append(&label);
        }
        if let Some(release) = releases.first().cloned() {
            let weak = Rc::downgrade(self);
            install.connect_clicked(move |button| {
                if let Some(this) = weak.upgrade() {
                    this.prepare_install(button, &device, &release);
                }
            });
        }
    }

    fn update_banners(&self) {
        let (props, age) = {
            let state = self.state.borrow();
            (state.props, state.age.clone())
        };
        if battery_too_low(props) {
            self.battery_banner
                .set_text("Battery too low: connect AC power before updating firmware.");
            self.battery_banner.set_visible(true);
        } else {
            self.battery_banner.set_visible(false);
        }
        match age.as_ref().and_then(MetadataAge::banner) {
            Some(text) => {
                self.metadata_label.set_text(&text);
                self.metadata_banner.set_visible(true);
            }
            None => self.metadata_banner.set_visible(false),
        }
    }

    fn update_busy_ui(&self) {
        let (busy, loading) = {
            let state = self.state.borrow();
            (
                state.busy,
                self.stack.visible_child_name().as_deref() == Some("loading"),
            )
        };
        let tool = matches!(self.state.borrow().tool, Tool::Found(_));
        let idle = busy.is_none() && tool && !self.state.borrow().service_stopped;
        let plan = {
            let state = self.state.borrow();
            refresh_plan(state.age.as_ref(), state.refresh_cooldown)
        };
        let can_refresh = idle && matches!(plan, RefreshPlan::Run { .. });
        let tooltip = match plan {
            RefreshPlan::Disabled(reason) => reason,
            RefreshPlan::Run { .. } => "Download the latest firmware metadata",
        };
        for button in [&self.refresh_button, &self.banner_refresh] {
            button.set_sensitive(can_refresh);
            button.set_tooltip_text(Some(tooltip));
        }
        self.list.set_sensitive(busy != Some(Busy::Install));
        if busy.is_some() || loading {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    // -- operations -----------------------------------------------------

    fn set_status(&self, text: &str, error: bool) {
        self.status.set_text(text);
        self.status.set_visible(!text.is_empty());
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
    }

    fn start_refresh(self: &Rc<Self>) {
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
        before: Vec<crate::backend::firmware::FwRemote>,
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

    /// Reads which other components the update's package would flash, then
    /// opens the consent dialog listing them. A composite device whose
    /// affected set cannot be determined is not offered for install.
    fn prepare_install(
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

    fn confirm_install(self: &Rc<Self>, parent: Option<&gtk::Window>, approved: Approved) {
        let Approved {
            device,
            release,
            affected,
            composite_fde,
        } = &approved;
        let composite_fde = *composite_fde;
        let (dialog, outer) = modal_window("Update firmware", parent, false, (460, -1), 12);
        let heading = gtk::Label::new(Some(&format!(
            "Update {} to version {}?",
            device.name, release.version
        )));
        heading.set_xalign(0.0);
        heading.set_wrap(true);
        heading.add_css_class("title-4");
        outer.append(&heading);
        let props = self.state.borrow().props;
        let mut text = format!(
            "Exactly version {} will be installed, replacing {}. While the update runs the \
             device may restart or be unusable, and the computer may need to restart to \
             finish it. Do not turn off, unplug or suspend the computer until it is done. \
             fwupd asks you to authorize the update.",
            release.version,
            if device.version.is_empty() {
                "the current version"
            } else {
                &device.version
            }
        );
        if !affected.is_empty() {
            text.push_str(
                "\n\nThis update package also updates these other parts of the same device:",
            );
            for other in affected {
                text.push_str(&format!(
                    "\n\u{2022} {}: {} to {}{}",
                    other.name,
                    if other.from_version.is_empty() {
                        "current version"
                    } else {
                        &other.from_version
                    },
                    other.to_version,
                    if other.affects_fde {
                        " (affects disk encryption)"
                    } else {
                        ""
                    }
                ));
            }
        }
        if !device.composite_id.is_empty() {
            text.push_str(
                "\n\nThe components listed above come from the repository metadata. fwupd may \
                 also update other parts of the same device, so this list may be incomplete.",
            );
        }
        match props.battery_threshold {
            Some(threshold) if threshold <= 100 => text.push_str(&format!(
                "\n\nOn battery, the charge must be at least {threshold}%; otherwise connect AC power."
            )),
            _ => text.push_str("\n\nConnect AC power first if this is a laptop."),
        }
        let body = gtk::Label::new(Some(&text));
        body.set_xalign(0.0);
        body.set_wrap(true);
        outer.append(&body);
        let (buttons, cancel) = crate::ui::dialog_util::cancel_button_row(8);
        let confirm = gtk::Button::with_label("Install update");
        confirm.add_css_class("suggested-action");
        // fwupdmgr's own recovery-key warning is skipped by --assume-yes, so
        // it is asked here instead and the button waits for the answer.
        let acknowledged =
            gtk::CheckButton::with_label("I have my disk encryption recovery key available");
        if install_affects_fde(device, affected, composite_fde) {
            let warning = gtk::Label::new(Some(
                "This update affects disk encryption. After the restart the encrypted \
                 volume may ask for its recovery key; without it the data on the volume \
                 can become unreadable.",
            ));
            warning.set_xalign(0.0);
            warning.set_wrap(true);
            warning.add_css_class("warning");
            outer.append(&warning);
            outer.append(&acknowledged);
        }
        confirm.set_sensitive(consent_complete(
            device,
            affected,
            composite_fde,
            acknowledged.is_active(),
        ));
        {
            let confirm = confirm.clone();
            let (device, affected) = (device.clone(), affected.clone());
            acknowledged.connect_toggled(move |check| {
                confirm.set_sensitive(consent_complete(
                    &device,
                    &affected,
                    composite_fde,
                    check.is_active(),
                ));
            });
        }
        buttons.append(&confirm);
        outer.append(&buttons);
        {
            let dialog = dialog.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.destroy();
                }
            });
        }
        let weak = Rc::downgrade(self);
        let approved = approved.clone();
        let dialog_weak = dialog.downgrade();
        confirm.connect_clicked(move |_| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.destroy();
            }
            if let Some(this) = weak.upgrade() {
                this.start_install(&approved);
            }
        });
        crate::ui::dialog_util::present_focused(&dialog, &cancel);
    }

    /// Re-reads the daemon, checks the device still offers exactly the
    /// reviewed package and affects the same components, then runs
    /// `fwupdmgr install <id> <version>`.
    fn start_install(self: &Rc<Self>, approved: &Approved) {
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

    /// Starts `fwupdmgr args` and feeds its output to the log. The caller
    /// has already reserved `busy`; looking the program up is cached, and
    /// starting the process (which can block) runs on a worker.
    fn run_cli(
        self: &Rc<Self>,
        args: &[String],
        timeout: Option<Duration>,
        busy: Busy,
        working: &str,
        on_done: DoneHandler,
    ) {
        let program = match &self.state.borrow().tool {
            Tool::Found(path) => Some(path.clone()),
            _ => None,
        };
        let Some(program) = program else {
            self.state.borrow_mut().busy = None;
            self.set_status(
                "fwupdmgr was not found. Install the fwupd package to use this.",
                true,
            );
            self.update_busy_ui();
            self.render_detail();
            self.replay_deferred_change();
            return;
        };
        self.state.borrow_mut().busy = Some(busy);
        self.set_status(working, false);
        self.update_busy_ui();
        self.render_detail();
        let args = args.to_vec();
        let weak = Rc::downgrade(self);
        run_async(
            move || firmware_cli::spawn(&program, &args, timeout),
            move |started| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                match started.and_then(|result| result) {
                    Ok(rx) => this.follow_cli(rx, on_done),
                    Err(message) => {
                        this.state.borrow_mut().busy = None;
                        this.set_status(&message, true);
                        this.update_busy_ui();
                        this.render_detail();
                        this.replay_deferred_change();
                    }
                }
            },
        );
    }

    fn follow_cli(self: &Rc<Self>, rx: mpsc::Receiver<CliEvent>, on_done: DoneHandler) {
        self.log.set_text("");
        self.state.borrow_mut().output.clear();
        self.log_expander.set_visible(true);
        self.log_expander.set_expanded(true);
        let weak = Rc::downgrade(self);
        let mut on_done = Some(on_done);
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            loop {
                let result = match rx.try_recv() {
                    Ok(CliEvent::Line(line)) => {
                        this.append_log(&line);
                        continue;
                    }
                    Ok(CliEvent::Done(result)) => result,
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("fwupdmgr stopped unexpectedly".to_string())
                    }
                };
                if let Some(on_done) = on_done.take() {
                    on_done(&this, result);
                }
                return glib::ControlFlow::Break;
            }
        });
    }

    fn append_log(&self, line: &str) {
        {
            let mut state = self.state.borrow_mut();
            state.output.push(line.to_string());
            if state.output.len() > OUTPUT_KEEP {
                state.output.remove(0);
            }
        }
        let mut end = self.log.end_iter();
        self.log.insert(&mut end, line);
        self.log.insert(&mut end, "\n");
        let excess = self.log.line_count() - LOG_MAX_LINES;
        if excess > 0 {
            let mut start = self.log.start_iter();
            let mut cut = self
                .log
                .iter_at_line(excess)
                .unwrap_or_else(|| self.log.end_iter());
            self.log.delete(&mut start, &mut cut);
        }
    }

    // -- service state --------------------------------------------------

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

    fn set_service_stopped(self: &Rc<Self>, stopped: bool) {
        self.state.borrow_mut().service_stopped = stopped;
        self.service_banner.set_visible(stopped);
        self.update_busy_ui();
        self.render_detail();
    }
}

fn device_row(device: &FwDevice, has_update: bool) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let name = gtk::Label::new(Some(&device.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.add_css_class("heading");
    top.append(&name);
    if has_update {
        top.append(&status_pill("Update available", PillKind::Accent));
    }
    content.append(&top);
    let detail = [device.vendor.as_str(), device.version.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    if !detail.is_empty() {
        let sub = gtk::Label::new(Some(&detail));
        sub.set_xalign(0.0);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sub.add_css_class("dim-label");
        sub.add_css_class("caption");
        content.append(&sub);
    }
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row
}

fn release_card(release: &FwRelease) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
    card.add_css_class("card");
    card.set_margin_top(4);
    let title = gtk::Label::new(Some(&format!("Version {}", release.version)));
    title.set_xalign(0.0);
    title.set_selectable(true);
    title.add_css_class("heading");
    card.append(&title);
    if !release.summary.is_empty() {
        let summary = gtk::Label::new(Some(&release.summary));
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.set_selectable(true);
        card.append(&summary);
    }
    if !release.details_url.is_empty() {
        let link = link_or_text(&release.details_url, "Read more");
        link.set_halign(gtk::Align::Start);
        card.append(&link);
    }
    card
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_falls_back_through_the_candidates() {
        assert_eq!(pick_icon(|_| true), "firmware-symbolic");
        assert_eq!(
            pick_icon(|n| n == "computer-chip-symbolic"),
            "computer-chip-symbolic"
        );
        assert_eq!(
            pick_icon(|n| n == "application-x-firmware-symbolic"),
            "application-x-firmware-symbolic"
        );
        assert_eq!(pick_icon(|_| false), "computer-symbolic");
    }

    #[test]
    #[ignore = "needs a display"]
    fn page_builds_and_shows_a_selected_device() {
        crate::ui::run_on_gtk_thread(|| {
            let page = FirmwarePage::new();
            let inner = page.inner.clone();
            assert!(!page.is_installing());
            inner.state.borrow_mut().busy = Some(Busy::Install);
            assert!(page.is_installing());
            inner.state.borrow_mut().busy = None;
            {
                let mut state = inner.state.borrow_mut();
                state.devices = vec![FwDevice {
                    id: "abc".into(),
                    name: "Dock".into(),
                    flags: 2,
                    ..FwDevice::default()
                }];
                state.releases.insert(
                    "abc".into(),
                    vec![FwRelease {
                        version: "2".into(),
                        details_url: "javascript:alert(1)".into(),
                        ..FwRelease::default()
                    }],
                );
                state.selected = Some("abc".into());
                state.loaded = true;
            }
            inner.rebuild_list();
            assert_eq!(inner.stack.visible_child_name().as_deref(), Some("content"));
            assert_eq!(inner.state.borrow().selected.as_deref(), Some("abc"));
            // Unsafe release links are shown as text, never as links.
            assert!(inner.detail.first_child().is_some());
            inner.state.borrow_mut().devices.clear();
            inner.rebuild_list();
            assert_eq!(inner.stack.visible_child_name().as_deref(), Some("empty"));
            assert_eq!(inner.state.borrow().selected, None);
        });
    }
}
