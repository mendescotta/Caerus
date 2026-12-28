// SPDX-License-Identifier: GPL-3.0-or-later
//! AppImages as a source of Discover: the installed ones, the AppImageHub
//! catalogue, and what their pages offer.

mod apps;
mod status;
#[cfg(test)]
mod tests;

pub(super) use crate::ui::appimage::icons::show as show_icon;

use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{fetch_feed, load_cached, Cached, HubApp, FEED_MAX_AGE};
#[cfg(test)]
use crate::backend::appimage_update::UpdateCheck;
use crate::ui::appimage::{foreign_section, repo_key, Actions, AppStatus, Job};
use crate::ui::catalog::category_icon;
use crate::ui::dialog_util::run_async;
use crate::ui::discover::set_entry_icon;
use crate::ui::discover_items::{AppKey, Entry, OfferKey};
use crate::ui::store_parts::{tile, AppPage, StatusLine, PAGE_ICON};
use apps::{is_github, products, store_apps, update_source_label, version, StoreApp};
use gtk::prelude::*;
use status::{chip, describe_check, follow};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub(crate) struct AppImageSource {
    actions: Rc<Actions>,
    catalogue: RefCell<Vec<Rc<HubApp>>>,
    /// What `entries` last listed.
    listed: RefCell<Vec<StoreApp>>,
    /// What `entries` last returned, until something changes: it is asked
    /// again after every package mark.
    unchanged: RefCell<Option<Vec<Entry>>>,
    /// The catalogue entry of every install seen, to follow a removed one.
    seen: RefCell<HashMap<PathBuf, String>>,
    loading: Cell<bool>,
    error: RefCell<Option<String>>,
    /// When the catalogue shown stops being fresh; `None` until a fresh one
    /// is loaded.
    fresh_until: Cell<Option<Instant>>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
    status: gtk::Box,
    message_line: StatusLine,
    catalogue_line: StatusLine,
    tools: gtk::Box,
}

impl AppImageSource {
    pub(crate) fn new() -> Rc<Self> {
        let source = Self::build();
        source.actions.reload();
        source
    }

    fn build() -> Rc<Self> {
        let actions = Rc::new(Actions::default());
        let tools = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let add = gtk::Button::with_label("Add AppImage…");
        add.set_halign(gtk::Align::Start);
        let weak = Rc::downgrade(&actions);
        add.connect_clicked(move |button| {
            if let Some(actions) = weak.upgrade() {
                actions.choose_and_add(button);
            }
        });
        tools.append(&add);
        tools.append(&foreign_section(&actions));
        Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let changed = weak.clone();
            actions.connect_changed(move || {
                if let Some(source) = changed.upgrade() {
                    source.notify();
                }
            });
            let retry = weak.clone();
            let catalogue_line = StatusLine::new(move || {
                if let Some(source) = retry.upgrade() {
                    source.load();
                }
            });
            let message_line = StatusLine::new(|| {});
            let status = gtk::Box::new(gtk::Orientation::Vertical, 6);
            status.append(&message_line.root);
            status.append(&catalogue_line.root);
            status.set_visible(false);
            Self {
                actions,
                catalogue: RefCell::default(),
                listed: RefCell::default(),
                unchanged: RefCell::default(),
                seen: RefCell::default(),
                loading: Cell::new(false),
                error: RefCell::default(),
                fresh_until: Cell::new(None),
                changed: RefCell::default(),
                status,
                message_line,
                catalogue_line,
                tools,
            }
        })
    }

    /// What went wrong or is loading; hidden when there is nothing to say.
    pub(crate) fn status(&self) -> &gtk::Box {
        &self.status
    }

    /// "Add AppImage…", and the AppImages Caerus does not manage.
    pub(crate) fn tools(&self) -> &gtk::Box {
        &self.tools
    }

    /// `changed` runs whenever the apps or what they are busy with changed.
    pub(crate) fn connect_changed(&self, changed: impl Fn() + 'static) {
        self.changed.replace(Some(Rc::new(changed)));
    }

    fn notify(&self) {
        self.unchanged.take();
        let message = self.actions.message();
        let error = self.error.borrow().clone();
        let empty = self.catalogue.borrow().is_empty();
        let catalogue = match error {
            _ if self.loading.get() => {
                empty.then(|| "Loading the AppImageHub catalogue…".to_string())
            }
            Some(e) if empty => Some(format!("Could not load the AppImageHub catalogue. {e}")),
            Some(e) => Some(format!(
                "Could not refresh the AppImageHub catalogue; showing the saved copy. {e}"
            )),
            None => None,
        };
        self.status
            .set_visible(message.is_some() || catalogue.is_some());
        let failed = message.as_ref().is_some_and(|(_, error)| *error);
        self.message_line
            .show(message.map(|(text, _)| text), failed, false);
        let failed = self.error.borrow().is_some();
        self.catalogue_line.show(catalogue, failed, failed);
        let changed = self.changed.borrow().clone();
        if let Some(changed) = changed {
            changed();
        }
    }

    /// Call it when the source is shown: loads the catalogue unless a fresh
    /// one is there.
    pub(crate) fn activate(self: &Rc<Self>) {
        let fresh = self
            .fresh_until
            .get()
            .is_some_and(|until| Instant::now() < until);
        // Tests stay off the network.
        if !fresh && !cfg!(test) {
            self.load();
        }
    }

    /// Reads the saved catalogue, and fetches a newer one when that is stale
    /// or missing.
    fn load(self: &Rc<Self>) {
        if self.loading.replace(true) {
            return;
        }
        self.error.replace(None);
        self.notify();
        let weak = Rc::downgrade(self);
        run_async(load_cached, move |cached| {
            let Some(source) = weak.upgrade() else { return };
            match cached {
                Ok(Cached::Fresh(apps, left)) => return source.loaded(Ok(apps), left),
                Ok(Cached::Stale(apps)) => {
                    source.set_catalogue(apps);
                    source.notify();
                }
                Ok(Cached::Missing) | Err(_) => {}
            }
            run_async(fetch_feed, move |result| {
                if let Some(source) = weak.upgrade() {
                    source.loaded(result.and_then(|r| r), FEED_MAX_AGE);
                }
            });
        });
    }

    fn set_catalogue(&self, apps: Vec<HubApp>) {
        self.catalogue
            .replace(apps.into_iter().map(Rc::new).collect());
    }

    fn loaded(&self, result: Result<Vec<HubApp>, String>, fresh_for: Duration) {
        self.loading.set(false);
        match result {
            Ok(apps) => {
                self.set_catalogue(apps);
                self.fresh_until.set(Instant::now().checked_add(fresh_for));
            }
            Err(e) => {
                self.error.replace(Some(e));
            }
        }
        self.notify();
    }

    pub(crate) fn entries(&self) -> Vec<Entry> {
        if let Some(entries) = &*self.unchanged.borrow() {
            return entries.clone();
        }
        let apps = store_apps(&self.catalogue.borrow(), self.actions.apps(), |app| {
            self.actions.origin(app)
        });
        let mut seen = self.seen.borrow_mut();
        let entries: Vec<_> = apps
            .iter()
            .map(|app| {
                if let Some(installed) = &app.installed {
                    let path = installed.desktop_path.clone();
                    match &app.hub {
                        Some(hub) => seen.insert(path, repo_key(hub)),
                        None => seen.remove(&path),
                    };
                }
                let status = app.installed.as_ref().map(|app| self.actions.status(app));
                app.entry(status.as_ref())
            })
            .collect();
        self.listed.replace(apps);
        self.unchanged.replace(Some(entries.clone()));
        entries
    }

    /// The same app under the key it has now, after it was installed or
    /// removed. Another copy of a removed app is not the same.
    pub(super) fn follow(&self, key: &AppKey) -> Option<OfferKey> {
        let (hub, was_installed) = match key {
            AppKey::Catalogue(hub) => (hub.clone(), false),
            AppKey::Installed(path) => (self.seen.borrow().get(path)?.clone(), true),
        };
        let listed = self.listed.borrow();
        let app = listed
            .iter()
            .filter(|app| app.installed.is_some() != was_installed)
            .find(|app| app.hub.as_deref().is_some_and(|app| repo_key(app) == hub))?;
        Some(OfferKey::AppImage(app.key()))
    }

    /// Fills the page of `wanted`; false, leaving the page alone, when it is
    /// gone.
    pub(super) fn fill(self: &Rc<Self>, page: &AppPage, wanted: &AppKey) -> bool {
        let app = self
            .listed
            .borrow()
            .iter()
            .find(|app| app.key() == *wanted)
            .cloned();
        let Some(app) = app else { return false };
        let shown = app.entry(None);
        page.clear();
        set_entry_icon(&page.icon, PAGE_ICON, &shown);
        page.name.set_text(&shown.name);
        page.developer.set_text(&shown.developer);
        // A hub text can be long: it goes where long texts go.
        page.description.set_text(&shown.summary);
        page.description.set_visible(!shown.summary.is_empty());
        if cfg!(target_env = "musl") {
            page.set_note(
                "Most AppImages need glibc and may not run on this system.",
                false,
            );
        }
        match (&app.installed, &app.hub) {
            (Some(installed), _) => self.show_installed(page, installed),
            (None, Some(hub)) => self.show_install(page, hub),
            (None, None) => {}
        }
        add_tiles(page, &app, shown.category);
        if let Some((owner, repo)) = app.hub.as_deref().map(|hub| &hub.github) {
            page.set_links(&[(&format!("https://github.com/{owner}/{repo}"), "GitHub")]);
        }
        true
    }

    fn show_installed(self: &Rc<Self>, page: &AppPage, app: &AppImageApp) {
        let status = self.actions.status(app);
        page.set_chip(Some(chip(&status)));
        let missing = matches!(status, AppStatus::Missing);
        let can_update = matches!(&status, AppStatus::Checked(check)
            if is_github(app) && check.release().is_some());
        let busy = matches!(status, AppStatus::Updating(_) | AppStatus::Removing);
        match &status {
            AppStatus::Missing => page.set_note(
                "AppImage file is missing — Remove cleans up its launcher",
                false,
            ),
            AppStatus::Checking => page.set_note("Checking for updates…", false),
            AppStatus::Checked(check) => {
                let (text, class, detail) = describe_check(app, check);
                let note = if detail.is_empty() { text } else { &detail };
                page.set_note(note, class == "chip-err");
            }
            AppStatus::Updating(progress) => follow(page, progress, "Starting update…"),
            AppStatus::Idle | AppStatus::Removing => {}
        }
        if !missing {
            let open = self.add_action(
                page,
                "Open",
                "suggested-action",
                app,
                |actions, app, button| {
                    actions.launch(app, button.display());
                },
            );
            // Removal trashes the AppImage before its launcher.
            open.set_sensitive(!matches!(status, AppStatus::Removing));
            if can_update {
                self.add_action(
                    page,
                    "Update",
                    "suggested-action",
                    app,
                    |actions, app, button| {
                        actions.update(app, window(button).as_ref());
                    },
                );
            }
            let check =
                self.add_action(page, "Check for Updates", "flat", app, |actions, app, _| {
                    actions.check(app);
                });
            check.set_sensitive(!busy && !matches!(status, AppStatus::Checking));
            let options = self.add_action(
                page,
                "Launch Options…",
                "flat",
                app,
                |actions, app, button| {
                    actions.edit_launch_options(app, window(button).as_ref());
                },
            );
            options.set_sensitive(!busy);
        }
        let remove = self.add_action(
            page,
            "Remove",
            "destructive-action",
            app,
            |actions, app, button| {
                actions.remove(app, window(button).as_ref());
            },
        );
        remove.set_sensitive(!busy);
    }

    fn show_install(self: &Rc<Self>, page: &AppPage, hub: &Rc<HubApp>) {
        let job = self.actions.job(&repo_key(hub));
        let label = match &job {
            Some(Job::Failed(message)) => {
                page.set_note(message, true);
                "Retry"
            }
            _ => "Install AppImage",
        };
        let weak = Rc::downgrade(self);
        let hub = hub.clone();
        let install = page.add_action(label, Some("suggested-action"), move |button| {
            if let Some(source) = weak.upgrade() {
                let products = products(&source.catalogue.borrow(), &hub);
                source
                    .actions
                    .install(&hub, products, window(button).as_ref());
            }
        });
        if let Some(Job::Running(progress)) = &job {
            install.set_sensitive(false);
            follow(page, progress, "Looking up the latest release…");
        }
    }

    fn add_action(
        &self,
        page: &AppPage,
        label: &str,
        class: &str,
        app: &AppImageApp,
        run: impl Fn(&Rc<Actions>, &AppImageApp, &gtk::Button) + 'static,
    ) -> gtk::Button {
        let weak = Rc::downgrade(&self.actions);
        let app = app.clone();
        page.add_action(label, Some(class), move |button| {
            if let Some(actions) = weak.upgrade() {
                run(&actions, &app, button);
            }
        })
    }
}

fn window(button: &gtk::Button) -> Option<gtk::Window> {
    button.root().and_downcast()
}

fn add_tiles(page: &AppPage, app: &StoreApp, category: &str) {
    let add = |icon: &str, value: &str, caption: &str| {
        page.tiles.insert(&tile(icon, value, caption), -1);
    };
    if let Some(app) = &app.installed {
        let version = version(app);
        add(
            "software-update-available-symbolic",
            version,
            "Installed version",
        );
    }
    let source = match (&app.installed, app.hub.as_deref()) {
        (None, Some(HubApp { github, .. })) => format!("GitHub · {}/{}", github.0, github.1),
        (app, _) => update_source_label(app.as_ref().map_or("", |app| &app.update_source)),
    };
    add("network-server-symbolic", &source, "Source");
    let license = app.hub.as_ref().and_then(|app| app.license.as_deref());
    if let Some(license) = license.filter(|license| !license.is_empty()) {
        add("text-x-generic-symbolic", license, "License");
    }
    if app.hub.is_some() {
        add(category_icon(category), category, "Category");
    }
}

#[cfg(test)]
impl AppImageSource {
    /// A source that looks at neither the computer nor the network.
    pub(crate) fn for_test() -> Rc<Self> {
        Self::build()
    }

    pub(crate) fn set_for_test(&self, catalogue: Vec<HubApp>, apps: Vec<AppImageApp>) {
        self.set_catalogue(catalogue);
        self.actions.set_for_test(apps, Vec::new());
    }

    pub(crate) fn checked_for_test(&self, app: &AppImageApp, check: UpdateCheck) {
        self.actions.checked_for_test(app, check);
    }

    pub(crate) fn updating_for_test(&self, app: &AppImageApp) {
        self.actions.updating_for_test(app);
    }

    pub(crate) fn fail_for_test(&self, message: &str) {
        self.loaded(Err(message.into()), Duration::ZERO);
    }
}
