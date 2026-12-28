//! AppImages as a source of Discover: the installed ones, the AppImageHub
//! catalogue, and what their pages offer.
use super::appimage::{foreign_section, icons, repo_key, Actions, AppStatus, Job, Progress};
use super::catalog::category_icon;
use super::discover::set_entry_icon;
use super::discover_items::{category_of, AppKey, Entry, Icon, Offer, OfferKey};
use super::store_parts::{tile, AppPage, StatusLine, PAGE_ICON};
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{
    fetch_feed, installed_app, load_cached, same_repo, Cached, HubApp, FEED_MAX_AGE,
};
use crate::backend::appimage_update::{Release, UpdateCheck, UpdateProgress};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use crate::ui::dialog_util::run_async;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) use icons::show as show_icon;

/// An installed AppImage, a catalogue entry, or both.
#[derive(Clone)]
struct StoreApp {
    installed: Option<AppImageApp>,
    hub: Option<Rc<HubApp>>,
}

/// A catalogue entry by its repository, or by its name when it has none.
fn hub_key(app: &HubApp) -> String {
    repo_key(app).unwrap_or_else(|| app.name.clone())
}

impl StoreApp {
    fn key(&self) -> AppKey {
        match (&self.installed, &self.hub) {
            (Some(app), _) => AppKey::Installed(app.desktop_path.clone()),
            (None, hub) => AppKey::Catalogue(hub.as_deref().map(hub_key).unwrap_or_default()),
        }
    }

    fn entry(&self, status: Option<&AppStatus>) -> Entry {
        let hub = self.hub.as_deref();
        let installed = self.installed.as_ref();
        let name = installed.map(|app| &app.name).or(hub.map(|app| &app.name));
        let summary = match (hub, installed) {
            (Some(hub), _) if !hub.description.is_empty() => hub.description.clone(),
            (_, Some(app)) => version(app).to_string(),
            _ => String::new(),
        };
        let icon = match (installed.and_then(|app| app.icon_path.clone()), hub) {
            (Some(file), _) => Icon::File(file),
            (
                None,
                Some(HubApp {
                    icon: Some(icon), ..
                }),
            ) => Icon::Hub(icon.clone()),
            _ => Icon::None,
        };
        Entry {
            name: name.cloned().unwrap_or_default(),
            developer: match (hub, installed) {
                (Some(hub), _) => developer(hub),
                (None, Some(app)) => update_source_label(&app.update_source),
                (None, None) => String::new(),
            },
            summary,
            category: category_of(hub.map_or(&[], |app| &app.categories)),
            icon,
            offers: vec![Offer {
                key: OfferKey::AppImage(self.key()),
                installed: installed.is_some(),
                chip: status.map(chip),
            }],
        }
    }
}

/// The names of the catalogue entries sharing `app`'s repository, its own
/// included.
fn products(catalogue: &[Rc<HubApp>], app: &HubApp) -> Vec<String> {
    let mut names: Vec<_> = catalogue
        .iter()
        .filter(|other| same_repo(other, app))
        .map(|other| other.name.clone())
        .collect();
    if !names.contains(&app.name) {
        names.push(app.name.clone());
    }
    names
}

/// The catalogue entry `app` updates from.
fn hub_for(catalogue: &[Rc<HubApp>], app: &AppImageApp) -> Option<Rc<HubApp>> {
    let app = std::slice::from_ref(app);
    let found = catalogue.iter().find(|hub| {
        // Finding a repository's products scans the whole catalogue: only do
        // it for the app's own. With none named, any install matches.
        installed_app(hub, &[], app).is_some() && {
            let products = products(catalogue, hub);
            let products: Vec<_> = products.iter().map(String::as_str).collect();
            installed_app(hub, &products, app).is_some()
        }
    });
    found.cloned()
}

/// Every installed app once, then every catalogue entry that is not
/// installed. `origin` is the `repo_key` an app is known to come from.
fn store_apps(
    catalogue: &[Rc<HubApp>],
    installed: Vec<AppImageApp>,
    origin: impl Fn(&AppImageApp) -> Option<String>,
) -> Vec<StoreApp> {
    let mut apps: Vec<_> = installed
        .into_iter()
        .map(|app| {
            let by_origin = origin(&app)
                .and_then(|key| catalogue.iter().find(|hub| hub_key(hub) == key).cloned());
            StoreApp {
                hub: by_origin.or_else(|| hub_for(catalogue, &app)),
                installed: Some(app),
            }
        })
        .collect();
    let taken: HashSet<_> = apps
        .iter()
        .filter_map(|app| app.hub.as_deref().map(hub_key))
        .collect();
    let rest = catalogue
        .iter()
        .filter(|hub| !taken.contains(&hub_key(hub)));
    apps.extend(rest.map(|hub| StoreApp {
        installed: None,
        hub: Some(hub.clone()),
    }));
    apps
}

fn version(app: &AppImageApp) -> &str {
    if app.version.is_empty() {
        "Version unknown"
    } else {
        &app.version
    }
}

/// The line under a card's name: its author, else its categories, else its repository.
fn developer(app: &HubApp) -> String {
    if let Some(author) = &app.author {
        return author.clone();
    }
    if !app.categories.is_empty() {
        return app.categories.join(", ");
    }
    match &app.github {
        Some((owner, repo)) => format!("{owner}/{repo}"),
        None => "AppImageHub".to_string(),
    }
}

fn update_source_label(update_source: &str) -> String {
    match parse_update_source(update_source) {
        UpdateSource::None => "No update source".to_string(),
        UpdateSource::Embedded(_) => "Embedded updates".to_string(),
        UpdateSource::GitHub { owner, repo, .. } => format!("GitHub · {owner}/{repo}"),
    }
}

fn is_github(app: &AppImageApp) -> bool {
    matches!(
        parse_update_source(&app.update_source),
        UpdateSource::GitHub { .. }
    )
}

/// Chip text and class, plus a longer detail line, for a check result.
fn describe_check(app: &AppImageApp, check: &UpdateCheck) -> (&'static str, &'static str, String) {
    let with_integrity = |mut detail: String, release: &Release| {
        if release.sha256.is_none() {
            detail.push_str(" · No published SHA-256 digest");
        }
        detail
    };
    match check {
        UpdateCheck::UpToDate => ("Up to date", "chip-ok", String::new()),
        UpdateCheck::Available(release) if release.tag == app.version => (
            "Update available",
            "chip-warn",
            with_integrity(format!("A new {} build is available", release.tag), release),
        ),
        UpdateCheck::Available(release) => (
            "Update available",
            "chip-warn",
            with_integrity(format!("Update to {} available", release.tag), release),
        ),
        UpdateCheck::VersionUnknown(release) => (
            "Update available",
            "chip-accent",
            with_integrity(format!("Latest release is {}", release.tag), release),
        ),
        UpdateCheck::UnsupportedSource => (
            "Manual updates",
            "chip-accent",
            "Update manually — see upstream".to_string(),
        ),
        UpdateCheck::NoSource => (
            "Manual updates",
            "chip-accent",
            "No update information — update manually".to_string(),
        ),
        UpdateCheck::CheckFailed(message) => ("Check failed", "chip-err", message.clone()),
    }
}

/// An installed app's chip, on its card and its page.
fn chip(status: &AppStatus) -> (&'static str, &'static str) {
    match status {
        AppStatus::Missing => ("File missing", "chip-err"),
        AppStatus::Updating(_) => ("Updating…", "chip-accent"),
        AppStatus::Removing => ("Removing…", "chip-warn"),
        AppStatus::Checked(check) if check.release().is_some() => ("Update available", "chip-warn"),
        _ => ("Installed", "chip-ok"),
    }
}

/// Shows `progress` on `page`, now and until the page is filled again or the
/// work ends. `waiting` is said until there is any.
fn follow(page: &AppPage, progress: &Progress, waiting: &'static str) {
    let show = move |note: &gtk::Label, bar: &gtk::ProgressBar, progress: &Progress| {
        let now = progress.lock().ok().and_then(|now| *now);
        note.set_text(&now.map_or(waiting.to_string(), UpdateProgress::describe));
        match now.and_then(UpdateProgress::fraction) {
            Some(fraction) => bar.set_fraction(fraction),
            None => bar.pulse(),
        }
    };
    show(&page.note, &page.progress, progress);
    page.note.set_visible(true);
    page.progress.set_visible(true);
    let (note, bar) = (page.note.downgrade(), page.progress.downgrade());
    // Weak: whoever does the work drops it when done.
    let progress = Arc::downgrade(progress);
    let (fills, fill) = (page.fills.clone(), page.fills.get());
    glib::timeout_add_local(Duration::from_millis(150), move || {
        let (Some(note), Some(bar), Some(progress)) =
            (note.upgrade(), bar.upgrade(), progress.upgrade())
        else {
            return glib::ControlFlow::Break;
        };
        if fills.get() != fill {
            return glib::ControlFlow::Break;
        }
        show(&note, &bar, &progress);
        glib::ControlFlow::Continue
    });
}

pub struct AppImageSource {
    actions: Rc<Actions>,
    catalogue: RefCell<Vec<Rc<HubApp>>>,
    /// What `entries` last listed.
    listed: RefCell<Vec<StoreApp>>,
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
    pub fn new() -> Rc<Self> {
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
    pub fn status(&self) -> &gtk::Box {
        &self.status
    }

    /// "Add AppImage…", and the AppImages Caerus does not manage.
    pub fn tools(&self) -> &gtk::Box {
        &self.tools
    }

    /// `changed` runs whenever the apps or what they are busy with changed.
    pub fn connect_changed(&self, changed: impl Fn() + 'static) {
        self.changed.replace(Some(Rc::new(changed)));
    }

    fn notify(&self) {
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
    pub fn activate(self: &Rc<Self>) {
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

    pub fn entries(&self) -> Vec<Entry> {
        let apps = store_apps(&self.catalogue.borrow(), self.actions.apps(), |app| {
            self.actions.origin(app)
        });
        let mut seen = self.seen.borrow_mut();
        let entries = apps
            .iter()
            .map(|app| {
                if let (Some(installed), Some(hub)) = (&app.installed, &app.hub) {
                    seen.insert(installed.desktop_path.clone(), hub_key(hub));
                }
                let status = app.installed.as_ref().map(|app| self.actions.status(app));
                app.entry(status.as_ref())
            })
            .collect();
        self.listed.replace(apps);
        entries
    }

    /// The same app under the key it has now, after it was installed or
    /// removed.
    pub(super) fn follow(&self, key: &AppKey) -> Option<OfferKey> {
        let hub = match key {
            AppKey::Catalogue(hub) => hub.clone(),
            AppKey::Installed(path) => self.seen.borrow().get(path)?.clone(),
        };
        let listed = self.listed.borrow();
        let app = listed
            .iter()
            .find(|app| app.hub.as_deref().is_some_and(|app| hub_key(app) == hub))?;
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
        add_links(page, app.hub.as_deref());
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
        // Without a repository only the project's page can be opened.
        let Some(key) = repo_key(hub) else { return };
        let job = self.actions.job(&key);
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
    let repo = app.hub.as_ref().and_then(|app| app.github.as_ref());
    let source = match (&app.installed, repo) {
        (Some(app), _) => update_source_label(&app.update_source),
        (None, Some((owner, repo))) => format!("GitHub · {owner}/{repo}"),
        (None, None) => "AppImageHub".to_string(),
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

fn add_links(page: &AppPage, hub: Option<&HubApp>) {
    let Some(hub) = hub else { return };
    let github = hub
        .github
        .as_ref()
        .map(|(owner, repo)| format!("https://github.com/{owner}/{repo}"));
    let links: Vec<_> = [
        (hub.project_url.as_deref(), "Website"),
        (github.as_deref(), "GitHub"),
    ]
    .into_iter()
    .filter_map(|(url, label)| Some((url?, label)))
    .collect();
    page.set_links(&links);
}

#[cfg(test)]
impl AppImageSource {
    /// A source that looks at neither the computer nor the network.
    pub fn for_test() -> Rc<Self> {
        Self::build()
    }

    pub fn set_for_test(&self, catalogue: Vec<HubApp>, apps: Vec<AppImageApp>) {
        self.set_catalogue(catalogue);
        self.actions.set_for_test(apps, Vec::new());
    }

    pub fn fail_for_test(&self, message: &str) {
        self.loaded(Err(message.into()), Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(github: Option<(&str, &str)>) -> HubApp {
        HubApp {
            name: "App".into(),
            description: String::new(),
            categories: Vec::new(),
            author: None,
            license: None,
            icon: None,
            github: github.map(|(o, r)| (o.into(), r.into())),
            project_url: None,
        }
    }

    #[test]
    fn cards_name_the_author_or_the_categories_or_the_repository() {
        let mut app = hub(Some(("me", "app")));
        assert_eq!(developer(&app), "me/app");
        app.categories = vec!["Graphics".into(), "Utility".into()];
        assert_eq!(developer(&app), "Graphics, Utility");
        app.author = Some("Ada".into());
        assert_eq!(developer(&app), "Ada");
        assert_eq!(developer(&hub(None)), "AppImageHub");
    }

    fn installed(name: &str, source: &str) -> AppImageApp {
        AppImageApp {
            name: name.into(),
            desktop_path: format!("/nonexistent/{name}.desktop").into(),
            update_source: source.into(),
            ..Default::default()
        }
    }

    fn catalogue(names: &[&str]) -> Vec<Rc<HubApp>> {
        let entry = |name: &&str| HubApp {
            name: (*name).into(),
            ..hub(Some(("me", name)))
        };
        names.iter().map(entry).map(Rc::new).collect()
    }

    /// Each app's name, and whether it is installed and in the catalogue.
    fn listed(apps: &[StoreApp]) -> Vec<(String, bool, bool)> {
        let row = |app: &StoreApp| {
            let name = app.entry(None).name;
            (name, app.installed.is_some(), app.hub.is_some())
        };
        apps.iter().map(row).collect()
    }

    #[test]
    fn an_installed_app_replaces_its_catalogue_entry() {
        let apps = store_apps(
            &catalogue(&["Alpha", "Alpine"]),
            vec![
                installed("Alpha", "github:me/Alpha@latest:Alpha-*.AppImage"),
                installed("Tiled", ""),
            ],
            |_| None,
        );
        assert_eq!(
            listed(&apps),
            [
                ("Alpha".to_string(), true, true),
                ("Tiled".to_string(), true, false),
                ("Alpine".to_string(), false, true),
            ]
        );
    }

    #[test]
    fn two_copies_of_one_app_stay_separate() {
        let source = "github:me/Alpha@latest:Alpha-*.AppImage";
        let copies = vec![installed("One", source), installed("Two", source)];
        let apps = store_apps(&catalogue(&["Alpha"]), copies, |_| None);
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().all(|app| app.hub.is_some()));
        assert_ne!(apps[0].key(), apps[1].key());
    }

    #[test]
    fn an_app_is_known_by_the_entry_it_was_installed_from() {
        // Its recorded update source names another repository.
        let app = installed("Alpha", "github:other/repo@latest:*.AppImage");
        let origin = |_: &AppImageApp| Some("me/alpha#Alpha".to_string());
        let apps = store_apps(&catalogue(&["Alpha"]), vec![app], origin);
        assert_eq!(listed(&apps), [("Alpha".to_string(), true, true)]);
    }

    #[test]
    fn installed_cards_name_their_state() {
        assert_eq!(chip(&AppStatus::Missing), ("File missing", "chip-err"));
        assert_eq!(chip(&AppStatus::Removing), ("Removing…", "chip-warn"));
        assert_eq!(chip(&AppStatus::Checking), ("Installed", "chip-ok"));
        let updating = AppStatus::Updating(Progress::default());
        assert_eq!(chip(&updating), ("Updating…", "chip-accent"));
        let current = AppStatus::Checked(UpdateCheck::UpToDate);
        assert_eq!(chip(&current), ("Installed", "chip-ok"));
    }
}
