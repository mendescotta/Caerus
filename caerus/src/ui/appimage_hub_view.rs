//! The AppImages page's "Find" view: search the AppImageHub catalogue and
//! install an app from its latest GitHub release.

use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{
    self, cached_icon, candidate_assets, installed_app, load_cached, prepare_install, search,
    Cached, HubApp, PreparedInstall, RESULT_LIMIT,
};
use crate::backend::appimage_update::{fetch_release, ReleaseAsset, UpdateProgress};
use crate::ui::dialog_util::run_async;
use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

/// What a result row's main button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Install,
    Open,
    /// No GitHub repository: only the project page can be opened.
    LinkOnly,
}

fn row_action(app: &HubApp, installed: bool) -> RowAction {
    match (&app.github, installed) {
        (None, _) => RowAction::LinkOnly,
        (Some(_), true) => RowAction::Open,
        (Some(_), false) => RowAction::Install,
    }
}

type Progress = Arc<Mutex<Option<UpdateProgress>>>;

/// An install's state, kept by repository so it survives re-rendering.
enum Job {
    Running(Progress),
    Failed(String),
    /// Installed in this session. Shown as installed even before the page's
    /// list has reloaded, and even when the app's recorded update source
    /// names another repository; `confirmed` once a list has included it,
    /// after which its absence means it was removed.
    Installed {
        app: Box<AppImageApp>,
        confirmed: bool,
    },
}

/// The app installed from the repository `key` in this session, if any.
fn installed_job<'a>(jobs: &'a HashMap<String, Job>, key: &str) -> Option<&'a AppImageApp> {
    match jobs.get(key) {
        Some(Job::Installed { app, .. }) => Some(app),
        _ => None,
    }
}

/// Updates session installs against the page's current list.
fn reconcile_installed(jobs: &mut HashMap<String, Job>, integrated: &[AppImageApp]) {
    jobs.retain(|_, job| {
        let Job::Installed { app, confirmed } = job else {
            return true;
        };
        let listed = integrated
            .iter()
            .any(|other| other.desktop_path == app.desktop_path);
        if listed {
            *confirmed = true;
        }
        listed || !*confirmed
    });
}

/// Whether showing the view should (re)load the catalogue: on first use,
/// and again after a load that left no apps or a refresh that failed.
fn should_load(loading: bool, attempted: bool, have_apps: bool, refresh_failed: bool) -> bool {
    !loading && (!attempted || !have_apps || refresh_failed)
}

/// Whether to ask before installing an asset whose download cannot be
/// checked against a published digest.
fn needs_digest_confirmation(asset: &ReleaseAsset) -> bool {
    asset.release.sha256.is_none()
}

/// An asset as the chooser lists it: name, size, and a missing digest.
fn asset_label(asset: &ReleaseAsset) -> String {
    let mut notes = Vec::new();
    if let Some(size) = asset.release.size {
        notes.push(glib::format_size(size).to_string());
    }
    if needs_digest_confirmation(asset) {
        notes.push("no published SHA-256 digest".to_string());
    }
    if notes.is_empty() {
        asset.name.clone()
    } else {
        format!("{} ({})", asset.name, notes.join(", "))
    }
}

/// Icon downloads: each icon fetched once however many rows show it, at
/// most `limit` at a time, in the order asked (rows are built top-down, so
/// the top results first), and none for rows that
/// are gone by the time a slot frees up. `W` is how a waiting row is held.
struct IconQueue<W> {
    limit: usize,
    running: usize,
    pending: std::collections::VecDeque<String>,
    waiting: HashMap<String, Vec<W>>,
}

impl<W> IconQueue<W> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            running: 0,
            pending: std::collections::VecDeque::new(),
            waiting: HashMap::new(),
        }
    }

    /// Adds a waiter for `key`; true when this is the first, so the icon
    /// was queued.
    fn request(&mut self, key: String, waiter: W) -> bool {
        let waiters = self.waiting.entry(key.clone()).or_default();
        waiters.push(waiter);
        if waiters.len() > 1 {
            return false;
        }
        self.pending.push_back(key);
        true
    }

    /// The next icon to fetch, if a slot is free; marks it running.
    fn next(&mut self, live: &dyn Fn(&W) -> bool) -> Option<String> {
        while self.running < self.limit {
            let key = self.pending.pop_front()?;
            let waiters = self.waiting.get_mut(&key)?;
            waiters.retain(|w| live(w));
            if waiters.is_empty() {
                self.waiting.remove(&key);
                continue;
            }
            self.running += 1;
            return Some(key);
        }
        None
    }

    /// Ends `key`'s fetch, handing back its waiters.
    fn done(&mut self, key: &str) -> Vec<W> {
        self.running = self.running.saturating_sub(1);
        self.waiting.remove(key).unwrap_or_default()
    }
}

fn repo_key(app: &HubApp) -> Option<String> {
    app.github
        .as_ref()
        .map(|(owner, repo)| format!("{}/{}", owner.to_lowercase(), repo.to_lowercase()))
}

struct Inner {
    widget: gtk::Box,
    entry: gtk::SearchEntry,
    status: gtk::Label,
    list: gtk::ListBox,
    apps: RefCell<Rc<Vec<HubApp>>>,
    integrated: RefCell<Vec<AppImageApp>>,
    /// A load of the catalogue has been started at least once.
    attempted: Cell<bool>,
    loading: Cell<bool>,
    refresh_error: RefCell<Option<String>>,
    jobs: RefCell<HashMap<String, Job>>,
    icons: RefCell<IconQueue<glib::WeakRef<gtk::Image>>>,
    /// Icons already loaded, by feed icon path, so re-rendering the
    /// results neither downloads nor decodes them again.
    textures: RefCell<HashMap<String, gtk::gdk::Texture>>,
    /// Icons that could not be loaded, not tried again this session.
    failed_icons: RefCell<std::collections::HashSet<String>>,
    on_installed: Box<dyn Fn()>,
    on_open: Box<dyn Fn(&AppImageApp)>,
}

/// Icons downloaded at the same time.
const ICON_FETCHES: usize = 4;
/// Loaded icons kept in memory; past this the cache starts over.
const ICON_CACHE: usize = 400;

/// The Find view.
#[derive(Clone)]
pub struct HubView {
    inner: Rc<Inner>,
}

/// A reference that does not keep the view alive, for its page's handlers.
#[derive(Clone)]
pub struct WeakHubView(Weak<Inner>);

impl WeakHubView {
    pub fn upgrade(&self) -> Option<HubView> {
        self.0.upgrade().map(|inner| HubView { inner })
    }
}

impl HubView {
    pub fn downgrade(&self) -> WeakHubView {
        WeakHubView(Rc::downgrade(&self.inner))
    }

    /// `on_open` gets the integrated app an "Open" button stands for.
    pub fn new(
        on_installed: impl Fn() + 'static,
        on_open: impl Fn(&AppImageApp) + 'static,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some("Search AppImageHub"));
        widget.append(&entry);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.add_css_class("dim-label");
        widget.append(&status);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&list));
        widget.append(&scroller);
        let inner = Rc::new(Inner {
            widget,
            entry,
            status,
            list,
            apps: RefCell::default(),
            integrated: RefCell::default(),
            attempted: Cell::new(false),
            loading: Cell::new(false),
            refresh_error: RefCell::default(),
            jobs: RefCell::default(),
            icons: RefCell::new(IconQueue::new(ICON_FETCHES)),
            textures: RefCell::default(),
            failed_icons: RefCell::default(),
            on_installed: Box::new(on_installed),
            on_open: Box::new(on_open),
        });
        {
            let weak = Rc::downgrade(&inner);
            inner.entry.connect_search_changed(move |_| {
                if let Some(inner) = weak.upgrade() {
                    render(&inner);
                }
            });
        }
        render(&inner);
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }

    /// Called when the view is shown: reads the cached catalogue, and
    /// fetches a newer one when the cache is stale or missing. Shown again
    /// after a load that failed, it tries again.
    pub fn activate(&self) {
        let inner = &self.inner;
        let have_apps = !inner.apps.borrow().is_empty();
        let refresh_failed = inner.refresh_error.borrow().is_some();
        if !should_load(
            inner.loading.get(),
            inner.attempted.get(),
            have_apps,
            refresh_failed,
        ) {
            return;
        }
        inner.attempted.set(true);
        inner.loading.set(true);
        inner.refresh_error.replace(None);
        render(inner);
        let weak = Rc::downgrade(inner);
        run_async(load_cached, move |cached| {
            let Some(inner) = weak.upgrade() else { return };
            let stale = match cached {
                Ok(Cached::Fresh(apps)) => {
                    inner.apps.replace(Rc::new(apps));
                    false
                }
                Ok(Cached::Stale(apps)) => {
                    inner.apps.replace(Rc::new(apps));
                    true
                }
                Ok(Cached::Missing) | Err(_) => true,
            };
            if !stale {
                inner.loading.set(false);
                render(&inner);
                return;
            }
            render(&inner);
            let weak = Rc::downgrade(&inner);
            run_async(appimage_hub::fetch_feed, move |result| {
                let Some(inner) = weak.upgrade() else { return };
                inner.loading.set(false);
                match result.and_then(|r| r) {
                    Ok(apps) => {
                        inner.apps.replace(Rc::new(apps));
                        inner.refresh_error.replace(None);
                    }
                    Err(e) => {
                        inner.refresh_error.replace(Some(e));
                    }
                }
                render(&inner);
            });
        });
    }

    /// The apps Caerus has integrated, to mark results as installed.
    pub fn set_integrated(&self, apps: Vec<AppImageApp>) {
        reconcile_installed(&mut self.inner.jobs.borrow_mut(), &apps);
        self.inner.integrated.replace(apps);
        render(&self.inner);
    }
}

fn count_text(shown: usize, total: usize) -> String {
    let results = if shown == 1 { "result" } else { "results" };
    if total > shown {
        format!(
            "{shown} {results}, and {} more: refine the search.",
            total - shown
        )
    } else {
        format!("{shown} {results}")
    }
}

fn status_text(inner: &Inner, shown: usize, total: usize, query: &str) -> String {
    let mut lines = Vec::new();
    let have_apps = !inner.apps.borrow().is_empty();
    if inner.loading.get() && !have_apps {
        lines.push("Loading the AppImageHub catalogue…".to_string());
    } else if let Some(error) = inner.refresh_error.borrow().as_ref() {
        lines.push(if have_apps {
            format!(
                "Could not refresh the catalogue; showing the saved copy. {error} \
                 (Switch views to try again.)"
            )
        } else {
            format!(
                "Could not load the AppImageHub catalogue. {error} (Switch views to try again.)"
            )
        });
    }
    if have_apps {
        if query.trim().is_empty() {
            lines.push("Type to search AppImageHub.".to_string());
        } else if total == 0 {
            lines.push("No AppImages match.".to_string());
        } else {
            lines.push(count_text(shown, total));
        }
    }
    if cfg!(target_env = "musl") {
        lines.push("Most AppImages need glibc and may not run on this system.".to_string());
    }
    lines.join("\n")
}

fn render(inner: &Rc<Inner>) {
    while let Some(row) = inner.list.first_child() {
        inner.list.remove(&row);
    }
    let apps = inner.apps.borrow().clone();
    let query = inner.entry.text();
    let (found, total) = search(&apps, &query, RESULT_LIMIT);
    inner
        .status
        .set_text(&status_text(inner, found.len(), total, &query));
    for app in found {
        inner.list.append(&row(inner, app));
    }
    pump_icons(inner);
}

/// The integrated app a result stands for: one updating from its
/// repository, or one installed from it in this session.
fn installed_for(inner: &Inner, app: &HubApp) -> Option<AppImageApp> {
    if let Some(found) = installed_app(app, &inner.integrated.borrow()) {
        return Some(found.clone());
    }
    let key = repo_key(app)?;
    installed_job(&inner.jobs.borrow(), &key).cloned()
}

/// Shows `app`'s icon in `image`: at once when loaded before, otherwise
/// once the icon queue gets to it.
fn request_icon(inner: &Inner, app: &HubApp, image: &gtk::Image) {
    let Some(key) = app.icon.clone() else { return };
    if let Some(texture) = inner.textures.borrow().get(&key) {
        image.set_paintable(Some(texture));
        return;
    }
    if inner.failed_icons.borrow().contains(&key) {
        return;
    }
    inner.icons.borrow_mut().request(key, image.downgrade());
}

/// Starts icon downloads while the queue has free slots.
fn pump_icons(inner: &Rc<Inner>) {
    loop {
        let next = inner
            .icons
            .borrow_mut()
            .next(&|image: &glib::WeakRef<gtk::Image>| image.upgrade().is_some());
        let Some(key) = next else { return };
        let weak = Rc::downgrade(inner);
        let icon = key.clone();
        run_async(
            move || {
                let app = HubApp {
                    name: String::new(),
                    description: String::new(),
                    categories: Vec::new(),
                    license: None,
                    icon: Some(icon),
                    github: None,
                    project_url: None,
                };
                let path = cached_icon(&app)?;
                gtk::gdk::Texture::from_filename(&path)
                    .map_err(|e| format!("could not load the icon: {e}"))
            },
            move |result| {
                let Some(inner) = weak.upgrade() else { return };
                let waiters = inner.icons.borrow_mut().done(&key);
                match result.and_then(|r| r) {
                    Ok(texture) => {
                        for image in waiters.iter().filter_map(glib::WeakRef::upgrade) {
                            image.set_paintable(Some(&texture));
                        }
                        let mut textures = inner.textures.borrow_mut();
                        if textures.len() >= ICON_CACHE {
                            textures.clear();
                        }
                        textures.insert(key, texture);
                    }
                    Err(_) => {
                        inner.failed_icons.borrow_mut().insert(key);
                    }
                }
                pump_icons(&inner);
            },
        );
    }
}

fn row(inner: &Rc<Inner>, app: &HubApp) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_top(6);
    row.set_margin_bottom(6);
    row.set_margin_start(8);
    row.set_margin_end(8);

    let icon = gtk::Image::from_icon_name("application-x-executable");
    icon.set_pixel_size(48);
    row.append(&icon);
    request_icon(inner, app, &icon);

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let name = gtk::Label::new(Some(&app.name));
    name.set_xalign(0.0);
    name.add_css_class("heading");
    text.append(&name);
    let description = gtk::Label::new(Some(&app.description));
    description.set_xalign(0.0);
    description.set_ellipsize(gtk::pango::EllipsizeMode::End);
    description.set_single_line_mode(true);
    text.append(&description);
    if !app.categories.is_empty() {
        let categories = gtk::Label::new(Some(&app.categories.join(", ")));
        categories.set_xalign(0.0);
        categories.add_css_class("dim-label");
        categories.add_css_class("caption");
        text.append(&categories);
    }
    let note = gtk::Label::new(None);
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.add_css_class("caption");
    note.set_visible(false);
    text.append(&note);
    let progress = gtk::ProgressBar::new();
    progress.set_visible(false);
    text.append(&progress);
    row.append(&text);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_valign(gtk::Align::Center);
    let action = row_action(app, installed_for(inner, app).is_some());
    if action != RowAction::LinkOnly {
        let button = gtk::Button::with_label(if action == RowAction::Open {
            "Open"
        } else {
            "Install"
        });
        if action == RowAction::Install {
            button.add_css_class("suggested-action");
        }
        buttons.append(&button);
        // Weak: the button's own handler must not keep the row alive.
        let parts = RowParts::new(&button, &note, &progress);
        if action == RowAction::Install {
            show_job(inner, app, &parts);
        }
        let weak = Rc::downgrade(inner);
        let app = app.clone();
        button.connect_clicked(move |_| {
            let Some(inner) = weak.upgrade() else { return };
            if action == RowAction::Open {
                if let Some(installed) = installed_for(&inner, &app) {
                    (inner.on_open)(&installed);
                }
            } else {
                start_install(&inner, &app, &parts);
            }
        });
    }
    if let Some(url) = &app.project_url {
        let link = gtk::Button::from_icon_name("web-browser-symbolic");
        link.set_tooltip_text(Some(url));
        let url = url.clone();
        link.connect_clicked(move |button| {
            let parent = button.root().and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&url).launch(parent.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        buttons.append(&link);
    }
    row.append(&buttons);
    row.upcast()
}

/// A result row's install widgets, held weakly: whatever holds these
/// (the row's own button handler, a running install) never keeps a row
/// alive after a re-render removes it.
#[derive(Clone)]
struct RowParts {
    button: glib::WeakRef<gtk::Button>,
    note: glib::WeakRef<gtk::Label>,
    progress: glib::WeakRef<gtk::ProgressBar>,
}

impl RowParts {
    fn new(button: &gtk::Button, note: &gtk::Label, progress: &gtk::ProgressBar) -> Self {
        Self {
            button: button.downgrade(),
            note: note.downgrade(),
            progress: progress.downgrade(),
        }
    }

    fn is_gone(&self) -> bool {
        self.button.upgrade().is_none()
    }

    fn window(&self) -> Option<glib::WeakRef<gtk::Window>> {
        self.button
            .upgrade()?
            .root()
            .and_downcast::<gtk::Window>()
            .map(|window| window.downgrade())
    }

    fn set_busy(&self) {
        if let Some(button) = self.button.upgrade() {
            button.set_sensitive(false);
        }
    }

    fn show_note(&self, text: &str, error: bool) {
        let Some(note) = self.note.upgrade() else {
            return;
        };
        note.set_text(text);
        note.set_visible(!text.is_empty());
        if error {
            note.add_css_class("error");
        } else {
            note.remove_css_class("error");
        }
    }

    fn show_progress(&self, progress: Option<UpdateProgress>) {
        let Some(bar) = self.progress.upgrade() else {
            return;
        };
        bar.set_visible(true);
        match progress {
            Some(UpdateProgress::Downloading { .. }) | None => {
                match progress.and_then(UpdateProgress::fraction) {
                    Some(fraction) => bar.set_fraction(fraction),
                    None => bar.pulse(),
                }
                self.show_note("Downloading…", false);
            }
            Some(UpdateProgress::Verifying) => self.show_note("Verifying…", false),
            Some(UpdateProgress::AwaitingRuntimeConsent) => {
                self.show_note("Waiting for your answer…", false);
            }
            Some(UpdateProgress::Installing) => self.show_note("Installing…", false),
        }
    }
}

/// Shows `app`'s install job, if any, on a freshly built row, and keeps a
/// running one's progress current.
fn show_job(inner: &Rc<Inner>, app: &HubApp, parts: &RowParts) {
    let Some(key) = repo_key(app) else { return };
    let running = match inner.jobs.borrow().get(&key) {
        None | Some(Job::Installed { .. }) => None,
        Some(Job::Failed(message)) => {
            if let Some(button) = parts.button.upgrade() {
                button.set_label("Retry");
            }
            parts.show_note(message, true);
            None
        }
        Some(Job::Running(progress)) => Some(progress.clone()),
    };
    if let Some(progress) = running {
        parts.set_busy();
        follow(inner, &key, parts, progress);
    }
}

/// Polls `progress` into the row until the row goes away or this job is no
/// longer the repository's running one.
fn follow(inner: &Rc<Inner>, key: &str, parts: &RowParts, progress: Progress) {
    parts.show_progress(progress.lock().ok().and_then(|p| *p));
    let weak = Rc::downgrade(inner);
    let key = key.to_owned();
    let parts = parts.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
        let Some(inner) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let current = matches!(
            inner.jobs.borrow().get(&key),
            Some(Job::Running(running)) if Arc::ptr_eq(running, &progress)
        );
        if !current || parts.is_gone() {
            return glib::ControlFlow::Break;
        }
        parts.show_progress(progress.lock().ok().and_then(|p| *p));
        glib::ControlFlow::Continue
    });
}

fn finish(inner: &Weak<Inner>, key: &str, result: Result<Option<AppImageApp>, String>) {
    let Some(inner) = inner.upgrade() else { return };
    let installed = match result {
        Ok(Some(app)) => {
            inner.jobs.borrow_mut().insert(
                key.to_owned(),
                Job::Installed {
                    app: Box::new(app),
                    confirmed: false,
                },
            );
            true
        }
        Ok(None) => {
            inner.jobs.borrow_mut().remove(key);
            false
        }
        Err(message) => {
            inner
                .jobs
                .borrow_mut()
                .insert(key.to_owned(), Job::Failed(message));
            false
        }
    };
    render(&inner);
    if installed {
        (inner.on_installed)();
    }
}

fn start_install(inner: &Rc<Inner>, app: &HubApp, parts: &RowParts) {
    let (Some(key), Some((owner, repo))) = (repo_key(app), app.github.clone()) else {
        return;
    };
    if matches!(inner.jobs.borrow().get(&key), Some(Job::Running(_))) {
        return;
    }
    let progress: Progress = Arc::default();
    inner
        .jobs
        .borrow_mut()
        .insert(key.clone(), Job::Running(progress.clone()));
    parts.set_busy();
    parts.show_note("Looking up the latest release…", false);
    let weak = Rc::downgrade(inner);
    let parent = parts.window();
    let app = app.clone();
    let parts = parts.clone();
    run_async(
        move || fetch_release(&owner, &repo, "latest"),
        move |result| {
            let assets = match result.and_then(|r| r) {
                Ok(assets) => assets,
                Err(e) => return finish(&weak, &key, Err(e)),
            };
            let names: Vec<String> = assets.iter().map(|a| a.name.clone()).collect();
            let arch = std::env::consts::ARCH;
            let candidates: Vec<ReleaseAsset> = candidate_assets(&assets, arch)
                .into_iter()
                .cloned()
                .collect();
            let (owner, repo) = app.github.clone().unwrap_or_default();
            let job = Install {
                weak,
                key,
                app,
                names,
                progress,
                parts,
                parent,
            };
            match candidates.len() {
                0 => finish(
                    &job.weak,
                    &job.key,
                    Err(format!(
                        "The latest release has no AppImage for {arch}: \
                         see https://github.com/{owner}/{repo}/releases/latest"
                    )),
                ),
                1 => job.confirm_then_download(candidates[0].clone()),
                _ => {
                    let Some(window) = job.parent.as_ref().and_then(glib::WeakRef::upgrade) else {
                        return finish(&job.weak, &job.key, Ok(None));
                    };
                    let name = job.app.name.clone();
                    choose_asset(&window, &name, candidates, move |chosen| match chosen {
                        Some(asset) => job.confirm_then_download(asset),
                        None => finish(&job.weak, &job.key, Ok(None)),
                    });
                }
            }
        },
    );
}

/// One install, from its asset choice onwards.
struct Install {
    weak: Weak<Inner>,
    key: String,
    app: HubApp,
    /// Every asset name of the release, for the recorded update pattern.
    names: Vec<String>,
    progress: Progress,
    parts: RowParts,
    parent: Option<glib::WeakRef<gtk::Window>>,
}

impl Install {
    /// Asks first when the asset's download cannot be checked against a
    /// published digest, the same disclosure an update gets.
    fn confirm_then_download(self, asset: ReleaseAsset) {
        if !needs_digest_confirmation(&asset) {
            return self.download(asset);
        }
        let Some(window) = self.parent.as_ref().and_then(glib::WeakRef::upgrade) else {
            return finish(&self.weak, &self.key, Ok(None));
        };
        let ask = gtk::AlertDialog::builder()
            .modal(true)
            .message("Install without a digest check?")
            .detail(format!(
                "The {} release of {} publishes no SHA-256 digest for {}, so Caerus cannot \
                 check that the download is the file the project published.",
                asset.release.tag, self.app.name, asset.name
            ))
            .buttons(["Cancel", "Install Anyway"])
            .cancel_button(0)
            .default_button(0)
            .build();
        ask.choose(Some(&window), gio::Cancellable::NONE, move |choice| {
            if choice.ok() == Some(1) {
                self.download(asset);
            } else {
                finish(&self.weak, &self.key, Ok(None));
            }
        });
    }

    fn download(self, asset: ReleaseAsset) {
        let Self {
            weak,
            key,
            app,
            names,
            progress,
            parts,
            parent,
        } = self;
        if let Some(inner) = weak.upgrade() {
            follow(&inner, &key, &parts, progress.clone());
        }
        let reporter = progress.clone();
        run_async(
            move || {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                prepare_install(&app, &asset, &names, &|p| {
                    if let Ok(mut current) = reporter.lock() {
                        *current = Some(p);
                    }
                })
            },
            move |result| {
                let staged = match result.and_then(|r| r) {
                    Ok(PreparedInstall::Installed(installed)) => {
                        return finish(&weak, &key, Ok(Some(installed)));
                    }
                    Ok(PreparedInstall::NeedsRuntimeConsent(staged)) => staged,
                    Err(e) => return finish(&weak, &key, Err(e)),
                };
                let Some(window) = parent.as_ref().and_then(glib::WeakRef::upgrade) else {
                    return finish(&weak, &key, Ok(None));
                };
                let ask = gtk::AlertDialog::builder()
                    .modal(true)
                    .message("Run this AppImage to install it?")
                    .detail(staged.detail())
                    .buttons(["Cancel", "Run and Install"])
                    .cancel_button(0)
                    .default_button(0)
                    .build();
                ask.choose(Some(&window), gio::Cancellable::NONE, move |choice| {
                    if choice.ok() != Some(1) {
                        return finish(&weak, &key, Ok(None));
                    }
                    if let Ok(mut current) = progress.lock() {
                        *current = Some(UpdateProgress::Installing);
                    }
                    run_async(
                        move || staged.install_with_runtime_consent(),
                        move |result| {
                            finish(&weak, &key, result.and_then(|r| r).map(Some));
                        },
                    );
                });
            },
        );
    }
}

/// Asks which of several matching AppImages to install.
fn choose_asset(
    parent: &gtk::Window,
    app_name: &str,
    assets: Vec<ReleaseAsset>,
    done: impl FnOnce(Option<ReleaseAsset>) + 'static,
) {
    let (dialog, outer) = crate::ui::dialog_util::modal_window(
        &format!("Install {app_name}"),
        Some(parent),
        true,
        (480, -1),
        12,
    );
    let label = gtk::Label::new(Some(
        "This release publishes several AppImages for this machine. Choose one:",
    ));
    label.set_xalign(0.0);
    label.set_wrap(true);
    outer.append(&label);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    for asset in &assets {
        let label = gtk::Label::new(Some(&asset_label(asset)));
        label.set_xalign(0.0);
        label.set_margin_top(6);
        label.set_margin_bottom(6);
        label.set_margin_start(8);
        list.append(&label);
    }
    list.select_row(list.row_at_index(0).as_ref());
    outer.append(&list);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let install = gtk::Button::with_label("Install");
    install.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&install);
    outer.append(&actions);
    let done = Rc::new(RefCell::new(Some(done)));
    {
        let done = done.clone();
        let dialog_ref = dialog.downgrade();
        let list = list.downgrade();
        install.connect_clicked(move |_| {
            let chosen = list
                .upgrade()
                .and_then(|list| list.selected_row())
                .and_then(|row| assets.get(usize::try_from(row.index()).ok()?).cloned());
            if let Some(done) = done.borrow_mut().take() {
                done(chosen);
            }
            if let Some(dialog) = dialog_ref.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let dialog_ref = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog_ref.upgrade() {
                dialog.close();
            }
        });
    }
    // Closing the window any other way cancels too.
    dialog.connect_close_request(move |_| {
        if let Some(done) = done.borrow_mut().take() {
            done(None);
        }
        glib::Propagation::Proceed
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(github: Option<(&str, &str)>) -> HubApp {
        HubApp {
            name: "App".into(),
            description: String::new(),
            categories: Vec::new(),
            license: None,
            icon: None,
            github: github.map(|(o, r)| (o.into(), r.into())),
            project_url: None,
        }
    }

    fn asset(sha256: Option<&str>, size: Option<u64>) -> ReleaseAsset {
        ReleaseAsset {
            name: "App-x86_64.AppImage".into(),
            release: crate::backend::appimage_update::Release {
                tag: "v1".into(),
                download_url: "https://example.invalid/App".into(),
                revision: String::new(),
                sha256: sha256.map(str::to_owned),
                size,
            },
        }
    }

    #[test]
    fn assets_without_a_digest_are_disclosed() {
        assert_eq!(asset_label(&asset(Some("ab"), None)), "App-x86_64.AppImage");
        assert_eq!(
            asset_label(&asset(None, None)),
            "App-x86_64.AppImage (no published SHA-256 digest)"
        );
        assert!(
            asset_label(&asset(Some("ab"), Some(2_000_000))).starts_with("App-x86_64.AppImage (")
        );
        assert!(!needs_digest_confirmation(&asset(Some("ab"), None)));
        assert!(needs_digest_confirmation(&asset(None, None)));
    }

    #[test]
    fn the_catalogue_is_loaded_again_until_it_succeeds() {
        // (loading, attempted, have apps, last refresh failed)
        assert!(should_load(false, false, false, false));
        assert!(!should_load(true, false, false, false));
        assert!(!should_load(true, true, false, true));
        assert!(!should_load(false, true, true, false));
        assert!(should_load(false, true, false, true));
        assert!(should_load(false, true, true, true));
        assert!(should_load(false, true, false, false));
    }

    fn integrated(desktop: &str) -> AppImageApp {
        AppImageApp {
            desktop_path: desktop.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_finished_install_stays_installed_until_it_is_removed() {
        let mut jobs = HashMap::new();
        jobs.insert(
            "me/app".to_string(),
            Job::Installed {
                app: Box::new(integrated("/d/app.desktop")),
                confirmed: false,
            },
        );
        // A list from before the install finished does not drop it.
        reconcile_installed(&mut jobs, &[integrated("/d/other.desktop")]);
        assert!(installed_job(&jobs, "me/app").is_some());
        // The reloaded list confirms it...
        reconcile_installed(&mut jobs, &[integrated("/d/app.desktop")]);
        assert!(installed_job(&jobs, "me/app").is_some());
        // ...and once it is gone from the list, so is the job.
        reconcile_installed(&mut jobs, &[]);
        assert!(installed_job(&jobs, "me/app").is_none());
        assert!(jobs.is_empty());
    }

    #[test]
    fn the_icon_queue_fetches_each_icon_once_and_skips_gone_rows() {
        let mut queue: IconQueue<Weak<()>> = IconQueue::new(2);
        let alive = Rc::new(());
        let gone = Rc::new(());
        assert!(queue.request("a".into(), Rc::downgrade(&alive)));
        // Already waited for: no second fetch.
        assert!(!queue.request("a".into(), Rc::downgrade(&alive)));
        assert!(queue.request("b".into(), Rc::downgrade(&gone)));
        assert!(queue.request("c".into(), Rc::downgrade(&alive)));
        drop(gone);
        let live = |w: &Weak<()>| w.strong_count() > 0;
        assert_eq!(queue.next(&live), Some("a".to_string()));
        // "b"'s only row is gone: skipped and forgotten.
        assert_eq!(queue.next(&live), Some("c".to_string()));
        // Two running: no more until one finishes.
        assert!(queue.request("d".into(), Rc::downgrade(&alive)));
        assert_eq!(queue.next(&live), None);
        assert_eq!(queue.done("a").len(), 2);
        assert_eq!(queue.next(&live), Some("d".to_string()));
        assert!(queue.request("b".into(), Rc::downgrade(&alive)));
    }

    /// The first button labelled `label` under `widget`.
    fn find_button(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            if button.label().as_deref() == Some(label) {
                return Some(button.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            if let Some(found) = find_button(&c, label) {
                return Some(found);
            }
            child = c.next_sibling();
        }
        None
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn re_rendering_and_dropping_the_view_free_its_rows() {
        crate::ui::run_on_gtk_thread(|| {
            let view = HubView::new(|| {}, |_| {});
            view.inner
                .apps
                .replace(Rc::new(vec![hub(Some(("me", "app")))]));
            view.inner.entry.set_text("app");
            render(&view.inner);
            let button = find_button(view.widget(), "Install").expect("an Install button");
            let weak_button = button.downgrade();
            drop(button);
            render(&view.inner);
            assert!(weak_button.upgrade().is_none(), "the old row was not freed");
            let weak_view = view.downgrade();
            let weak_widget = view.widget().downgrade();
            drop(view);
            assert!(weak_view.upgrade().is_none(), "the view was not freed");
            assert!(
                weak_widget.upgrade().is_none(),
                "the view's widget was not freed"
            );
        });
    }

    #[test]
    fn result_counts_use_the_right_number() {
        assert_eq!(count_text(1, 1), "1 result");
        assert_eq!(count_text(3, 3), "3 results");
        assert_eq!(
            count_text(100, 150),
            "100 results, and 50 more: refine the search."
        );
    }

    #[test]
    fn row_action_follows_github_and_installed_state() {
        assert_eq!(row_action(&hub(None), false), RowAction::LinkOnly);
        assert_eq!(row_action(&hub(None), true), RowAction::LinkOnly);
        assert_eq!(row_action(&hub(Some(("me", "app"))), true), RowAction::Open);
        assert_eq!(
            row_action(&hub(Some(("me", "app"))), false),
            RowAction::Install
        );
    }
}
