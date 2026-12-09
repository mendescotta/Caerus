//! The AppImages page's "Find" view: search the AppImageHub catalogue and
//! install an app from its latest GitHub release.

use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{
    self, cached_icon, candidate_assets, is_installed, load_cached, prepare_install, search,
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
    /// The cache was read (or tried) and, if stale, a fetch was started.
    loaded: Cell<bool>,
    loading: Cell<bool>,
    refresh_error: RefCell<Option<String>>,
    jobs: RefCell<HashMap<String, Job>>,
    on_installed: Box<dyn Fn()>,
    on_open: Box<dyn Fn(&HubApp)>,
}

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

    pub fn new(on_installed: impl Fn() + 'static, on_open: impl Fn(&HubApp) + 'static) -> Self {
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
            loaded: Cell::new(false),
            loading: Cell::new(false),
            refresh_error: RefCell::default(),
            jobs: RefCell::default(),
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
    /// fetches a newer one when the cache is stale or missing.
    pub fn activate(&self) {
        let inner = &self.inner;
        if inner.loaded.replace(true) {
            return;
        }
        inner.loading.set(true);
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
            format!("Could not refresh the catalogue; showing the saved copy. {error}")
        } else {
            format!("Could not load the AppImageHub catalogue. {error}")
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
    if app.icon.is_some() {
        let icon = icon.downgrade();
        let app = app.clone();
        run_async(
            move || cached_icon(&app),
            move |path| {
                if let (Some(icon), Ok(Ok(path))) = (icon.upgrade(), path) {
                    icon.set_from_file(Some(&path));
                }
            },
        );
    }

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
    let installed = is_installed(app, &inner.integrated.borrow());
    let action = row_action(app, installed);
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
        let parts = RowParts {
            button: button.clone(),
            note: note.clone(),
            progress: progress.clone(),
        };
        show_job(inner, app, &parts);
        let weak = Rc::downgrade(inner);
        let app = app.clone();
        button.connect_clicked(move |button| {
            let Some(inner) = weak.upgrade() else { return };
            if action == RowAction::Open {
                (inner.on_open)(&app);
            } else {
                start_install(&inner, &app, button, &parts);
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

#[derive(Clone)]
struct RowParts {
    button: gtk::Button,
    note: gtk::Label,
    progress: gtk::ProgressBar,
}

impl RowParts {
    fn show_note(&self, text: &str, error: bool) {
        self.note.set_text(text);
        self.note.set_visible(!text.is_empty());
        if error {
            self.note.add_css_class("error");
        } else {
            self.note.remove_css_class("error");
        }
    }

    fn show_progress(&self, progress: Option<UpdateProgress>) {
        self.progress.set_visible(true);
        match progress {
            Some(UpdateProgress::Downloading { .. }) | None => {
                match progress.and_then(UpdateProgress::fraction) {
                    Some(fraction) => self.progress.set_fraction(fraction),
                    None => self.progress.pulse(),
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
    match inner.jobs.borrow().get(&key) {
        None => {}
        Some(Job::Failed(message)) => {
            parts.button.set_label("Retry");
            parts.show_note(message, true);
        }
        Some(Job::Running(progress)) => {
            parts.button.set_sensitive(false);
            follow(parts, progress.clone());
        }
    }
}

/// Polls `progress` into the row until the row goes away or the job ends.
fn follow(parts: &RowParts, progress: Progress) {
    let parts_weak = (
        parts.button.downgrade(),
        parts.note.downgrade(),
        parts.progress.downgrade(),
    );
    parts.show_progress(progress.lock().ok().and_then(|p| *p));
    glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
        let (Some(button), Some(note), Some(bar)) = (
            parts_weak.0.upgrade(),
            parts_weak.1.upgrade(),
            parts_weak.2.upgrade(),
        ) else {
            return glib::ControlFlow::Break;
        };
        // The job holds the other reference; when it ends, so does this.
        if Arc::strong_count(&progress) < 2 {
            return glib::ControlFlow::Break;
        }
        let parts = RowParts {
            button,
            note,
            progress: bar,
        };
        parts.show_progress(progress.lock().ok().and_then(|p| *p));
        glib::ControlFlow::Continue
    });
}

fn finish(inner: &Weak<Inner>, key: &str, result: Result<Option<AppImageApp>, String>) {
    let Some(inner) = inner.upgrade() else { return };
    match result {
        Ok(Some(_)) => {
            inner.jobs.borrow_mut().remove(key);
            (inner.on_installed)();
        }
        Ok(None) => {
            inner.jobs.borrow_mut().remove(key);
        }
        Err(message) => {
            inner
                .jobs
                .borrow_mut()
                .insert(key.to_owned(), Job::Failed(message));
        }
    }
    render(&inner);
}

fn start_install(inner: &Rc<Inner>, app: &HubApp, button: &gtk::Button, parts: &RowParts) {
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
    button.set_sensitive(false);
    parts.show_note("Looking up the latest release…", false);
    let weak = Rc::downgrade(inner);
    let parent = button
        .root()
        .and_downcast::<gtk::Window>()
        .map(|w| w.downgrade());
    let app = app.clone();
    let parts = parts.clone();
    run_async(
        move || fetch_release(&owner, &repo, "latest"),
        move |result| {
            let assets = match result.and_then(|r| r) {
                Ok(assets) => assets,
                Err(e) => return finish(&weak, &key, Err(e)),
            };
            let arch = std::env::consts::ARCH;
            let candidates: Vec<ReleaseAsset> = candidate_assets(&assets, arch)
                .into_iter()
                .cloned()
                .collect();
            let (owner, repo) = app.github.clone().unwrap_or_default();
            match candidates.len() {
                0 => finish(
                    &weak,
                    &key,
                    Err(format!(
                        "The latest release has no AppImage for {arch}: \
                         see https://github.com/{owner}/{repo}/releases/latest"
                    )),
                ),
                1 => download(
                    &weak,
                    &key,
                    &app,
                    candidates[0].clone(),
                    progress,
                    &parts,
                    parent,
                ),
                _ => {
                    let Some(window) = parent.as_ref().and_then(glib::WeakRef::upgrade) else {
                        return finish(&weak, &key, Ok(None));
                    };
                    let weak = weak.clone();
                    let name = app.name.clone();
                    choose_asset(&window, &name, candidates, move |chosen| match chosen {
                        Some(asset) => download(&weak, &key, &app, asset, progress, &parts, parent),
                        None => finish(&weak, &key, Ok(None)),
                    });
                }
            }
        },
    );
}

fn download(
    weak: &Weak<Inner>,
    key: &str,
    app: &HubApp,
    asset: ReleaseAsset,
    progress: Progress,
    parts: &RowParts,
    parent: Option<glib::WeakRef<gtk::Window>>,
) {
    follow(parts, progress.clone());
    let app_for_work = app.clone();
    let reporter = progress.clone();
    let weak = weak.clone();
    let key = key.to_owned();
    run_async(
        move || {
            prepare_install(&app_for_work, &asset, &|p| {
                if let Ok(mut current) = reporter.lock() {
                    *current = Some(p);
                }
            })
        },
        move |result| {
            let staged = match result.and_then(|r| r) {
                Ok(PreparedInstall::Installed(installed)) => {
                    drop(progress);
                    return finish(&weak, &key, Ok(Some(installed)));
                }
                Ok(PreparedInstall::NeedsRuntimeConsent(staged)) => staged,
                Err(e) => return finish(&weak, &key, Err(e)),
            };
            let Some(window) = parent.and_then(|p| p.upgrade()) else {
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
                        drop(progress);
                        finish(&weak, &key, result.and_then(|r| r).map(Some));
                    },
                );
            });
        },
    );
}

fn human_size(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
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
        let text = match asset.release.size {
            Some(size) => format!("{}  ({})", asset.name, human_size(size)),
            None => asset.name.clone(),
        };
        let label = gtk::Label::new(Some(&text));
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
        let list = list.clone();
        install.connect_clicked(move |_| {
            let chosen = list
                .selected_row()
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
