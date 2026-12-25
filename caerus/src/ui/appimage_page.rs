//! AppImage management page: a sibling of the native/Flatpak pages, bound
//! to an `AppImageStore`. Entirely user-scope — no privileged session.
//!
//! Each integrated AppImage is a card in the style of Discover's app cards:
//! its icon, name and version, a Launch button, and its update controls.
use crate::backend::appimage::{
    list_integrated, set_launch_options, AppImageApp, AppImageAppObject, AppImageStore,
};
use crate::backend::appimage_foreign::{adopt, scan_user, ForeignAppImage};
use crate::backend::appimage_launch::LaunchOptions;
use crate::backend::appimage_update::{
    check_update, prepare_update, PreparedUpdate, Release, UpdateCheck, UpdateProgress,
};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use crate::ui::appimage_hub_view::HubView;
use crate::ui::dialog_util::{cancel_button_row, confirm, modal_window, run_async, Confirm, Line};
use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::ui::dialog_util;

/// The latest progress of an update, written by its worker thread and read
/// by the card showing it.
type SharedProgress = Arc<Mutex<Option<UpdateProgress>>>;

/// What an app is busy with.
#[derive(Clone)]
enum Busy {
    Removing,
    Updating(SharedProgress),
}

/// Integrations (by desktop path, their stable ID) that an Apply or a
/// Remove is changing right now. Keyed by ID, not by card: cards are
/// rebuilt on every reload, but a removal and an update of the same app
/// must never overlap — a late Apply would recreate a just-removed app.
#[derive(Clone, Default)]
struct BusyIds(Rc<RefCell<HashMap<PathBuf, Busy>>>);

impl BusyIds {
    /// Claims `id`; `false` if another action already holds it.
    fn claim(&self, id: &Path, busy: Busy) -> bool {
        let mut map = self.0.borrow_mut();
        if map.contains_key(id) {
            return false;
        }
        map.insert(id.to_path_buf(), busy);
        true
    }

    fn get(&self, id: &Path) -> Option<Busy> {
        self.0.borrow().get(id).cloned()
    }

    fn release(&self, id: &Path) {
        self.0.borrow_mut().remove(id);
    }
}

/// Where an app's update check stands.
#[derive(Clone, Debug, PartialEq)]
enum CheckStatus {
    /// Running; the number identifies this request.
    Running(u64),
    Done(UpdateCheck),
}

/// Update checks per installation. An entry belongs to the exact install
/// it was started for (the whole `AppImageApp`, not only its desktop path,
/// which a later install of the same name reuses), and a running check's
/// result is accepted only while its entry is still the one it started:
/// removing or updating the app forgets the entry, so a late result is
/// dropped instead of being offered to whatever is installed by then.
#[derive(Default)]
struct Checks {
    next_request: u64,
    entries: HashMap<PathBuf, (AppImageApp, CheckStatus)>,
}

impl Checks {
    /// Starts a check for `app`; returns its request number.
    fn begin(&mut self, app: &AppImageApp) -> u64 {
        self.next_request += 1;
        let request = self.next_request;
        self.entries.insert(
            app.desktop_path.clone(),
            (app.clone(), CheckStatus::Running(request)),
        );
        request
    }

    /// Records `result` for `request`; `false` (and nothing recorded) if
    /// that check was superseded or its app forgotten meanwhile.
    fn finish(&mut self, app: &AppImageApp, request: u64, result: UpdateCheck) -> bool {
        match self.entries.get_mut(&app.desktop_path) {
            Some((owner, status)) if owner == app && *status == CheckStatus::Running(request) => {
                *status = CheckStatus::Done(result);
                true
            }
            _ => false,
        }
    }

    fn forget(&mut self, id: &Path) {
        self.entries.remove(id);
    }

    /// The check for exactly this install, if any.
    fn status(&self, app: &AppImageApp) -> Option<CheckStatus> {
        self.entries
            .get(&app.desktop_path)
            .filter(|(owner, _)| owner == app)
            .map(|(_, status)| status.clone())
    }

    /// The release the finished check for this install offers.
    fn release(&self, app: &AppImageApp) -> Option<Release> {
        match self.status(app)? {
            CheckStatus::Done(check) => check.release().cloned(),
            CheckStatus::Running(_) => None,
        }
    }
}

/// Page-wide state the cards share. Holds no card widgets, so cards can
/// capture it strongly without a reference cycle.
/// Integrates `path` off the GTK thread. Reading the image and copying the
/// file (100+ MB across filesystems, say) would freeze the window for
/// seconds. Only the plain-data result crosses back to GTK.
fn add_appimage(
    button: &gtk::Button,
    state: &std::rc::Weak<State>,
    path: std::path::PathBuf,
    allow_runtime: bool,
) {
    button.set_sensitive(false);
    let button = button.clone();
    let state = state.clone();
    dialog_util::run_async_unfinished(
        move || crate::backend::appimage::integrate_with_consent(&path, allow_runtime),
        move |result| {
            button.set_sensitive(true);
            let Some(state) = state.upgrade() else { return };
            match result.and_then(|r| r) {
                Ok(_) => {
                    state.clear_error();
                    state.reload();
                }
                Err(e) => state.show_error(&e),
            }
        },
    );
}

fn check_before_add(button: gtk::Button, state: std::rc::Weak<State>, path: PathBuf) {
    button.set_sensitive(false);
    run_async(
        move || {
            let needs_runtime = crate::backend::appimage::extraction_runs_the_appimage(&path);
            (path, needs_runtime)
        },
        move |result| {
            let (path, needs_runtime) = match result {
                Ok(result) => result,
                Err(message) => {
                    if let Some(state) = state.upgrade() {
                        state.show_error(&message);
                    }
                    button.set_sensitive(true);
                    return;
                }
            };
            if !needs_runtime {
                add_appimage(&button, &state, path, false);
                return;
            }
            let Some(parent) = button.root().and_downcast::<gtk::Window>() else {
                button.set_sensitive(true);
                return;
            };
            // Running the extraction runtime requires explicit consent.
            let ask = gtk::AlertDialog::builder()
                .modal(true)
                .message("Run this AppImage to add it?")
                .detail(format!(
                    "Caerus has to start {} to read its menu entry and icon. \
                     The program runs with your permissions and can reach your \
                     files and the network. Only continue if you trust where it came from.",
                    path.display()
                ))
                .buttons(["Cancel", "Run and Add"])
                .cancel_button(0)
                .default_button(0)
                .build();
            ask.choose(Some(&parent), gio::Cancellable::NONE, move |choice| {
                if choice.ok() == Some(1) {
                    add_appimage(&button, &state, path, true);
                } else {
                    button.set_sensitive(true);
                }
            });
        },
    );
}

struct State {
    store: AppImageStore,
    status_label: gtk::Label,
    reload_request: Cell<u64>,
    busy: BusyIds,
    /// Update checks, kept here rather than on a card so a card rebuilt by
    /// a reload still shows them.
    checks: RefCell<Checks>,
    /// The card currently showing each app. Cards are rebuilt on every
    /// reload; work that finishes later reports to this one.
    cards: RefCell<HashMap<PathBuf, (AppImageApp, WeakCardParts)>>,
    /// AppImages on this computer that Caerus does not manage.
    foreign: RefCell<Vec<ForeignAppImage>>,
    foreign_section: gtk::Box,
    foreign_rows: gtk::ListBox,
    /// "empty" or "list".
    result_stack: gtk::Stack,
}

impl State {
    fn reload(self: &Rc<Self>) {
        let request = self.reload_request.get() + 1;
        self.reload_request.set(request);
        let state = Rc::downgrade(self);
        run_async(
            || (list_integrated(), scan_user()),
            move |result| {
                let Some(state) = state.upgrade() else { return };
                if state.reload_request.get() != request {
                    return;
                }
                match result {
                    Ok((apps, foreign)) => {
                        // The managed apps still show when the scan fails.
                        let foreign = foreign.unwrap_or_else(|message| {
                            state.show_error(&format!(
                                "Could not look for AppImages set up elsewhere: {message}"
                            ));
                            Vec::new()
                        });
                        state.foreign.replace(foreign);
                        render_foreign(&state);
                        state.cards.borrow_mut().clear();
                        state.store.replace_list(apps);
                        state.update_view();
                    }
                    Err(message) => state.show_error(&message),
                }
            },
        );
    }

    /// The card grid and the "Not managed by Caerus" section, or the empty
    /// page when both are empty.
    fn update_view(&self) {
        let any = self.store.list().n_items() > 0 || !self.foreign.borrow().is_empty();
        self.result_stack
            .set_visible_child_name(if any { "list" } else { "empty" });
    }

    fn show_status(&self, message: &str, error: bool) {
        if error {
            self.status_label.add_css_class("error");
        } else {
            self.status_label.remove_css_class("error");
        }
        self.status_label.set_text(message);
        self.status_label.set_visible(true);
    }

    fn show_error(&self, message: &str) {
        self.show_status(message, true);
    }

    fn clear_error(&self) {
        self.status_label.set_visible(false);
    }

    /// The live card showing exactly this install, if any.
    fn card_for(&self, app: &AppImageApp) -> Option<CardParts> {
        let cards = self.cards.borrow();
        let (owner, parts) = cards.get(&app.desktop_path)?;
        (owner == app).then(|| parts.upgrade()).flatten()
    }

    /// Shows this install's check status on its current card.
    fn render_check(&self, app: &AppImageApp) {
        let (Some(parts), Some(status)) = (self.card_for(app), self.checks.borrow().status(app))
        else {
            return;
        };
        match status {
            CheckStatus::Running(_) => {
                parts.check.set_sensitive(false);
                // Nothing to apply until this check reports: an earlier
                // result's Update button would do nothing meanwhile.
                parts.update.set_visible(false);
                parts.set_detail("Checking for updates…");
            }
            CheckStatus::Done(check) => {
                parts.show_check(app, &check);
                // An app being updated or removed keeps its buttons off.
                if self.busy.get(&app.desktop_path).is_none() {
                    parts.set_busy(false);
                }
            }
        }
    }

    fn show_busy(&self, name: &str) {
        self.show_error(&format!(
            "{name} is still being updated or removed; try again when that finishes"
        ));
    }
}

/// Fills the "Not managed by Caerus" section.
fn render_foreign(state: &Rc<State>) {
    while let Some(row) = state.foreign_rows.first_child() {
        state.foreign_rows.remove(&row);
    }
    let foreign = state.foreign.borrow();
    for found in foreign.iter() {
        state.foreign_rows.append(&foreign_row(state, found));
    }
    state.foreign_section.set_visible(!foreign.is_empty());
}

fn foreign_icon(found: &ForeignAppImage) -> gtk::Image {
    let image = match found.icon.as_deref() {
        // Loaded lazily, like the managed cards' icons: no decode or file
        // check on the GTK thread, and a missing file shows GTK's fallback.
        Some(icon) if Path::new(icon).is_absolute() => {
            gtk::Image::from_gicon(&gio::FileIcon::new(&gio::File::for_path(icon)))
        }
        Some(icon)
            if gtk::gdk::Display::default()
                .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(icon)) =>
        {
            gtk::Image::from_icon_name(icon)
        }
        _ => gtk::Image::from_icon_name("application-x-executable"),
    };
    image.set_pixel_size(40);
    image
}

fn foreign_row(state: &Rc<State>, found: &ForeignAppImage) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_start(10);
    row.set_margin_end(10);
    row.set_margin_top(8);
    row.set_margin_bottom(8);
    row.append(&foreign_icon(found));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let name = gtk::Label::new(Some(&found.name));
    name.set_xalign(0.0);
    name.add_css_class("heading");
    text.append(&name);
    let path = gtk::Label::new(Some(&found.path.display().to_string()));
    path.set_xalign(0.0);
    path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path.add_css_class("dim-label");
    path.add_css_class("caption");
    path.set_tooltip_text(Some(&found.path.display().to_string()));
    text.append(&path);
    row.append(&text);
    let manage = gtk::Button::with_label("Manage with Caerus");
    manage.set_valign(gtk::Align::Center);
    let weak = Rc::downgrade(state);
    let found = found.clone();
    manage.connect_clicked(move |button| {
        if let Some(state) = weak.upgrade() {
            confirm_adopt(&state, button, found.clone());
        }
    });
    row.append(&manage);
    row.upcast()
}

/// Asks before taking `found` over, listing every file it changes, then
/// asks again if the AppImage has to be run to read its launcher.
fn confirm_adopt(state: &Rc<State>, button: &gtk::Button, found: ForeignAppImage) {
    let Some(parent) = button.root().and_downcast::<gtk::Window>() else {
        return;
    };
    let plan: Vec<String> = found
        .plan()
        .iter()
        .map(|line| format!("• {line}"))
        .collect();
    let ask = gtk::AlertDialog::builder()
        .modal(true)
        .message(format!("Manage {} with Caerus?", found.name))
        .detail(format!(
            "{}\n\nTrashed files can be restored from the trash.",
            plan.join("\n")
        ))
        .buttons(["Cancel", "Manage"])
        .cancel_button(0)
        .default_button(0)
        .build();
    let weak = Rc::downgrade(state);
    let button = button.clone();
    let parent_ref = parent.downgrade();
    ask.choose(Some(&parent), gio::Cancellable::NONE, move |choice| {
        if choice.ok() != Some(1) {
            return;
        }
        button.set_sensitive(false);
        let path = found.path.clone();
        run_async(
            move || crate::backend::appimage::extraction_runs_the_appimage(&path),
            move |needs_runtime| {
                let needs_runtime = needs_runtime.unwrap_or(false);
                if !needs_runtime {
                    run_adopt(&weak, &button, found, false);
                    return;
                }
                let Some(parent) = parent_ref.upgrade() else {
                    button.set_sensitive(true);
                    return;
                };
                let ask = gtk::AlertDialog::builder()
                    .modal(true)
                    .message("Run this AppImage to read its menu entry?")
                    .detail(format!(
                        "Caerus has to start {} to read its menu entry and icon. \
                         The program runs with your permissions and can reach your \
                         files and the network. Only continue if you trust where it came from.",
                        found.path.display()
                    ))
                    .buttons(["Cancel", "Run and Continue"])
                    .cancel_button(0)
                    .default_button(0)
                    .build();
                ask.choose(Some(&parent), gio::Cancellable::NONE, move |choice| {
                    if choice.ok() == Some(1) {
                        run_adopt(&weak, &button, found, true);
                    } else {
                        button.set_sensitive(true);
                    }
                });
            },
        );
    });
}

fn run_adopt(
    state: &std::rc::Weak<State>,
    button: &gtk::Button,
    found: ForeignAppImage,
    allow_runtime: bool,
) {
    let state = state.clone();
    let button = button.clone();
    dialog_util::run_async_unfinished(
        move || adopt(&found, allow_runtime),
        move |result| {
            button.set_sensitive(true);
            let Some(state) = state.upgrade() else { return };
            match result.and_then(|r| r) {
                Ok(adopted) if adopted.warnings.is_empty() => state.clear_error(),
                Ok(adopted) => state.show_error(&format!(
                    "{} is managed by Caerus now, but: {}",
                    adopted.app.name,
                    adopted.warnings.join("; ")
                )),
                Err(e) => state.show_error(&e),
            }
            state.reload();
        },
    );
}

fn apps_of(list: &gio::ListStore) -> Vec<AppImageApp> {
    (0..list.n_items())
        .filter_map(|i| list.item(i))
        .map(|item| app_of(&item))
        .collect()
}

fn app_of(obj: &glib::Object) -> AppImageApp {
    obj.clone()
        .downcast::<AppImageAppObject>()
        .map(|o| o.app())
        .unwrap_or_default()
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

/// The icon the AppImage shipped, loaded straight from the file Caerus
/// installed (not by theme lookup, which can lag behind a new install).
fn app_icon(app: &AppImageApp, size: i32) -> gtk::Image {
    let image = match &app.icon_path {
        Some(path) => gtk::Image::from_gicon(&gio::FileIcon::new(&gio::File::for_path(path))),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    image.set_pixel_size(size);
    image.set_valign(gtk::Align::Start);
    image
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

const CHIP_CLASSES: [&str; 4] = ["chip-ok", "chip-warn", "chip-accent", "chip-err"];

/// The parts of a card that change after it is built.
#[derive(Clone)]
struct CardParts {
    chip: gtk::Label,
    detail: gtk::Label,
    progress: gtk::ProgressBar,
    launch: gtk::Button,
    update: gtk::Button,
    check: gtk::Button,
    remove: gtk::Button,
}

impl CardParts {
    fn show_check(&self, app: &AppImageApp, check: &UpdateCheck) {
        let (chip, class, detail) = describe_check(app, check);
        self.chip.set_text(chip);
        for c in CHIP_CLASSES {
            self.chip.remove_css_class(c);
        }
        self.chip.add_css_class(class);
        self.chip.set_visible(true);
        self.set_detail(&detail);
        self.update
            .set_visible(is_github(app) && check.release().is_some());
    }

    fn set_detail(&self, text: &str) {
        self.detail.set_text(text);
        self.detail.set_visible(!text.is_empty());
    }

    fn set_busy(&self, busy: bool) {
        for button in [&self.update, &self.check, &self.remove] {
            button.set_sensitive(!busy);
        }
    }

    /// Busy, and also not launchable: removal trashes the AppImage before
    /// its desktop entry. A failed removal's reload rebuilds the card with
    /// Launch back.
    fn set_removing(&self) {
        self.set_busy(true);
        self.launch.set_sensitive(false);
        self.set_detail("Removing…");
    }

    /// Shows `progress` on this card until the update it belongs to ends
    /// (or the card goes away).
    fn follow_progress(&self, state: &Rc<State>, id: PathBuf, progress: SharedProgress) {
        self.set_busy(true);
        self.progress.set_visible(true);
        self.set_detail("Starting update…");
        let parts = self.downgrade();
        let state = Rc::downgrade(state);
        glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
            let (Some(parts), Some(state)) = (parts.upgrade(), state.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if !matches!(state.busy.get(&id), Some(Busy::Updating(_))) {
                return glib::ControlFlow::Break;
            }
            let current = progress.lock().ok().and_then(|p| *p);
            match current {
                Some(p) => {
                    parts.set_detail(&p.describe());
                    match p.fraction() {
                        Some(f) => parts.progress.set_fraction(f),
                        None => parts.progress.pulse(),
                    }
                }
                None => parts.progress.pulse(),
            }
            glib::ControlFlow::Continue
        });
    }

    fn downgrade(&self) -> WeakCardParts {
        WeakCardParts {
            chip: self.chip.downgrade(),
            detail: self.detail.downgrade(),
            progress: self.progress.downgrade(),
            launch: self.launch.downgrade(),
            update: self.update.downgrade(),
            check: self.check.downgrade(),
            remove: self.remove.downgrade(),
        }
    }
}

/// `CardParts` held weakly, for work that may outlive its card.
#[derive(Clone)]
struct WeakCardParts {
    chip: glib::WeakRef<gtk::Label>,
    detail: glib::WeakRef<gtk::Label>,
    progress: glib::WeakRef<gtk::ProgressBar>,
    launch: glib::WeakRef<gtk::Button>,
    update: glib::WeakRef<gtk::Button>,
    check: glib::WeakRef<gtk::Button>,
    remove: glib::WeakRef<gtk::Button>,
}

impl WeakCardParts {
    fn upgrade(&self) -> Option<CardParts> {
        Some(CardParts {
            chip: self.chip.upgrade()?,
            detail: self.detail.upgrade()?,
            progress: self.progress.upgrade()?,
            launch: self.launch.upgrade()?,
            update: self.update.upgrade()?,
            check: self.check.upgrade()?,
            remove: self.remove.upgrade()?,
        })
    }
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.add_css_class("caption");
    label.add_css_class("dim-label");
    label
}

/// One integrated AppImage, laid out like a Discover app card.
fn card(state: &Rc<State>, app: AppImageApp) -> gtk::Widget {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.add_css_class("app-card");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    top.append(&app_icon(&app, 56));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_valign(gtk::Align::Center);
    text.set_hexpand(true);
    let name = gtk::Label::new(Some(&app.name));
    name.set_xalign(0.0);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.add_css_class("heading");
    text.append(&name);
    let version = if app.version.is_empty() {
        "Version unknown"
    } else {
        app.version.as_str()
    };
    text.append(&caption(version));
    text.append(&caption(&update_source_label(&app.update_source)));
    let chip = gtk::Label::new(None);
    chip.add_css_class("chip");
    chip.set_halign(gtk::Align::Start);
    chip.set_margin_top(4);
    chip.set_visible(false);
    text.append(&chip);
    top.append(&text);
    root.append(&top);

    let detail = gtk::Label::new(None);
    detail.set_xalign(0.0);
    detail.set_wrap(true);
    detail.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    detail.add_css_class("caption");
    detail.set_visible(false);
    root.append(&detail);

    let progress = gtk::ProgressBar::new();
    progress.set_visible(false);
    root.append(&progress);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let launch = gtk::Button::with_label("Launch");
    launch.add_css_class("pill-button");
    launch.add_css_class("suggested-action");
    let update = gtk::Button::with_label("Update");
    update.add_css_class("pill-button");
    update.set_visible(false);
    let check = gtk::Button::with_label("Check for Updates");
    check.add_css_class("flat");
    let options = gtk::Button::with_label("Launch Options…");
    options.add_css_class("flat");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let remove = gtk::Button::from_icon_name("user-trash-symbolic");
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove"));
    remove.update_property(&[gtk::accessible::Property::Label("Remove")]);
    actions.append(&launch);
    actions.append(&update);
    actions.append(&check);
    actions.append(&options);
    actions.append(&spacer);
    actions.append(&remove);
    root.append(&actions);

    let parts = CardParts {
        chip,
        detail,
        progress,
        launch,
        update,
        check,
        remove,
    };

    let id = app.desktop_path.clone();
    // A launcher left behind by a partial removal (or an AppImage deleted
    // by hand) can't run or update; Remove finishes cleaning it up.
    if !app.has_binary() {
        parts.launch.set_visible(false);
        parts.check.set_visible(false);
        options.set_visible(false);
        parts.set_detail("AppImage file is missing — Remove cleans up its launcher");
    }
    state
        .cards
        .borrow_mut()
        .insert(id.clone(), (app.clone(), parts.downgrade()));
    if app.has_binary() {
        state.render_check(&app);
    }
    match state.busy.get(&id) {
        Some(Busy::Updating(progress)) => parts.follow_progress(state, id.clone(), progress),
        Some(Busy::Removing) => parts.set_removing(),
        None => {}
    }

    connect_launch(state, &parts, &app);
    connect_check(state, &parts, &app);
    connect_update(state, &parts, &app);
    connect_remove(state, &parts, &app);
    connect_launch_options(state, &options, &app);
    root.upcast()
}

fn connect_launch(state: &Rc<State>, parts: &CardParts, app: &AppImageApp) {
    let state = Rc::downgrade(state);
    let app = app.clone();
    parts.launch.connect_clicked(move |button| {
        let state = state.clone();
        let app = app.clone();
        let to_read = app.clone();
        let display = button.display();
        run_async(
            move || to_read.launch_entry(),
            move |result| {
                let Some(state) = state.upgrade() else { return };
                if matches!(state.busy.get(&app.desktop_path), Some(Busy::Removing))
                    || state.card_for(&app).is_none()
                {
                    return;
                }
                let entry = result.and_then(|entry| entry);
                // The card's launcher identity no longer matches the file:
                // reload so the next click uses the current launcher.
                let stale = entry.is_err();
                let result = entry.and_then(|entry| {
                    let key_file = glib::KeyFile::new();
                    key_file
                        .load_from_data(&entry, glib::KeyFileFlags::NONE)
                        .map_err(|e| e.to_string())?;
                    let info = gio::DesktopAppInfo::from_keyfile(&key_file)
                        .ok_or_else(|| "invalid desktop entry".to_string())?;
                    let context = display.app_launch_context();
                    info.launch(&[], Some(&context)).map_err(|e| e.to_string())
                });
                match result {
                    Ok(()) => state.clear_error(),
                    Err(e) => state.show_error(&format!("could not launch {}: {e}", app.name)),
                }
                if stale {
                    state.reload();
                }
            },
        );
    });
}

fn connect_launch_options(state: &Rc<State>, button: &gtk::Button, app: &AppImageApp) {
    let state = Rc::downgrade(state);
    let app = app.clone();
    button.connect_clicked(move |button| {
        let Some(state) = state.upgrade() else { return };
        if state.busy.get(&app.desktop_path).is_some() {
            state.show_busy(&app.name);
            return;
        }
        let parent = button.root().and_downcast::<gtk::Window>();
        launch_options_dialog(parent.as_ref(), &state, &app);
    });
}

/// One environment variable row of the launch options editor.
#[derive(Clone)]
struct EnvRow {
    container: gtk::Box,
    name: gtk::Entry,
    value: gtk::Entry,
}

type EnvRows = Rc<RefCell<Vec<EnvRow>>>;

fn add_env_row(list: &gtk::Box, rows: &EnvRows, name: &str, value: &str) {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let name_entry = gtk::Entry::new();
    name_entry.set_text(name);
    name_entry.set_placeholder_text(Some("NAME"));
    name_entry.set_width_chars(16);
    name_entry.update_property(&[gtk::accessible::Property::Label("Variable name")]);
    let value_entry = gtk::Entry::new();
    value_entry.set_text(value);
    value_entry.set_placeholder_text(Some("value"));
    value_entry.set_hexpand(true);
    value_entry.update_property(&[gtk::accessible::Property::Label("Variable value")]);
    let remove = gtk::Button::from_icon_name("list-remove-symbolic");
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove variable"));
    remove.update_property(&[gtk::accessible::Property::Label("Remove variable")]);
    container.append(&name_entry);
    container.append(&gtk::Label::new(Some("=")));
    container.append(&value_entry);
    container.append(&remove);
    list.append(&container);
    rows.borrow_mut().push(EnvRow {
        container: container.clone(),
        name: name_entry,
        value: value_entry,
    });
    let list = list.downgrade();
    let rows = Rc::downgrade(rows);
    // The container owns this button: a strong reference here would be a cycle.
    let container = container.downgrade();
    remove.connect_clicked(move |_| {
        if let (Some(list), Some(rows), Some(container)) =
            (list.upgrade(), rows.upgrade(), container.upgrade())
        {
            list.remove(&container);
            rows.borrow_mut().retain(|row| row.container != container);
        }
    });
}

/// The options as typed: blank rows are skipped, nothing else is judged
/// here (`LaunchOptions::validated` does that).
fn typed_options(args: &gtk::Entry, rows: &EnvRows) -> LaunchOptions {
    LaunchOptions {
        args: args.text().to_string(),
        env: rows
            .borrow()
            .iter()
            .map(|row| {
                (
                    row.name.text().trim().to_string(),
                    row.value.text().to_string(),
                )
            })
            .filter(|(name, value)| !(name.is_empty() && value.is_empty()))
            .collect(),
    }
}

/// Editor for an app's extra arguments and environment variables. Save
/// rewrites the desktop entry; a failure is shown inside the dialog.
fn launch_options_dialog(parent: Option<&gtk::Window>, state: &Rc<State>, app: &AppImageApp) {
    let (dlg, outer) = modal_window("Launch options", parent, false, (520, -1), 10);

    let heading = gtk::Label::new(Some(&format!("Launch options for {}", app.name)));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    heading.add_css_class("heading");
    outer.append(&heading);

    outer.append(&caption(
        "Arguments (quotes group words; nothing is expanded)",
    ));
    let args = gtk::Entry::new();
    args.set_text(&app.launch.args);
    args.set_placeholder_text(Some("--ozone-platform=wayland"));
    args.set_activates_default(false);
    args.update_property(&[gtk::accessible::Property::Label("Arguments")]);
    outer.append(&args);

    outer.append(&caption("Environment variables"));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let rows: EnvRows = Rc::default();
    for (name, value) in &app.launch.env {
        add_env_row(&list, &rows, name, value);
    }
    // Bounded, so many rows cannot push Add Variable and Save off screen.
    let rows_scroll = gtk::ScrolledWindow::new();
    rows_scroll.set_child(Some(&list));
    rows_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    rows_scroll.set_propagate_natural_height(true);
    rows_scroll.set_max_content_height(240);
    outer.append(&rows_scroll);
    let add = gtk::Button::with_label("Add Variable");
    add.add_css_class("flat");
    add.set_halign(gtk::Align::Start);
    {
        let list = list.clone();
        let rows = rows.clone();
        add.connect_clicked(move |_| add_env_row(&list, &rows, "", ""));
    }
    outer.append(&add);

    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.set_selectable(true);
    error.add_css_class("error");
    error.set_visible(false);
    outer.append(&error);

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    btn_box.append(&save);
    outer.append(&btn_box);

    // Weak: the window owns these buttons, so a strong capture would keep
    // the closed editor's widget tree alive.
    let dlg_for_cancel = dlg.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(dlg) = dlg_for_cancel.upgrade() {
            dlg.close();
        }
    });

    let state = Rc::downgrade(state);
    let app = app.clone();
    let dlg_for_save = dlg.downgrade();
    save.connect_clicked(move |button| {
        let Some(state) = state.upgrade() else { return };
        let options = match typed_options(&args, &rows).validated() {
            Ok(options) => options,
            Err(message) => {
                error.set_text(&message);
                error.set_visible(true);
                return;
            }
        };
        error.set_visible(false);
        button.set_sensitive(false);
        let id = app.desktop_path.clone();
        let app = app.clone();
        let button = button.clone();
        let error = error.clone();
        let dlg = dlg_for_save.upgrade();
        let state = Rc::downgrade(&state);
        dialog_util::run_async_unfinished(
            move || set_launch_options(&app, &options),
            move |result| {
                button.set_sensitive(true);
                match result.and_then(|r| r) {
                    Ok(_) => {
                        if let Some(state) = state.upgrade() {
                            state.clear_error();
                            state.checks.borrow_mut().forget(&id);
                            state.reload();
                        }
                        if let Some(dlg) = &dlg {
                            dlg.close();
                        }
                    }
                    Err(message) => {
                        error.set_text(&message);
                        error.set_visible(true);
                    }
                }
            },
        );
    });

    dlg.present();
}

fn connect_check(state: &Rc<State>, parts: &CardParts, app: &AppImageApp) {
    let state = Rc::downgrade(state);
    let app = app.clone();
    parts.check.connect_clicked(move |_| {
        let Some(state) = state.upgrade() else { return };
        let request = state.checks.borrow_mut().begin(&app);
        state.render_check(&app);
        let state = Rc::downgrade(&state);
        let app_for_check = app.clone();
        let app = app.clone();
        run_async(
            move || check_update(&app_for_check),
            move |result| {
                let Some(state) = state.upgrade() else { return };
                // A spawn failure or a worker panic is reported the same
                // way a check that ran but failed is.
                let result = result.unwrap_or_else(UpdateCheck::CheckFailed);
                // Shown on whichever card shows this install now; dropped
                // if the app was removed or updated meanwhile.
                if state.checks.borrow_mut().finish(&app, request, result) {
                    state.render_check(&app);
                }
            },
        );
    });
}

fn finish_update(state: &Rc<State>, id: &Path, result: Result<Option<AppImageApp>, String>) {
    state.busy.release(id);
    match result {
        Ok(Some(app)) => {
            state.checks.borrow_mut().forget(id);
            state.show_status(&format!("Updated {}", app.name), false);
        }
        Ok(None) => {}
        Err(message) => state.show_error(&message),
    }
    state.reload();
}

fn connect_update(state: &Rc<State>, parts: &CardParts, app: &AppImageApp) {
    let state = Rc::downgrade(state);
    let weak_parts = parts.downgrade();
    let app = app.clone();
    parts.update.connect_clicked(move |button| {
        let (Some(state), Some(parts)) = (state.upgrade(), weak_parts.upgrade()) else {
            return;
        };
        if !is_github(&app) {
            return;
        }
        // The release shown on this card: both come from the same entry.
        let Some(release) = state.checks.borrow().release(&app) else {
            return;
        };
        let window = button.root().and_downcast::<gtk::Window>();
        if release.sha256.is_some() {
            return start_update(&state, &parts, &app, release, window);
        }
        let ask = gtk::AlertDialog::builder()
            .modal(true)
            .message("Update without a digest check?")
            .detail(format!(
                "The {} release of {} publishes no SHA-256 digest, so Caerus cannot check \
                 that the download is the file the project published.",
                release.tag, app.name
            ))
            .buttons(["Cancel", "Update Anyway"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let state = Rc::downgrade(&state);
        let weak_parts = weak_parts.clone();
        let app = app.clone();
        ask.choose(
            window.clone().as_ref(),
            gio::Cancellable::NONE,
            move |choice| {
                let (Some(state), 1) = (state.upgrade(), choice.unwrap_or(0)) else {
                    return;
                };
                // A reload may have rebuilt the card while the question was open.
                if let Some(parts) = state.card_for(&app).or_else(|| weak_parts.upgrade()) {
                    start_update(&state, &parts, &app, release, window);
                }
            },
        );
    });
}

fn start_update(
    state: &Rc<State>,
    parts: &CardParts,
    app: &AppImageApp,
    release: Release,
    parent: Option<gtk::Window>,
) {
    let progress: SharedProgress = Arc::default();
    if !state
        .busy
        .claim(&app.desktop_path, Busy::Updating(progress.clone()))
    {
        state.show_busy(&app.name);
        return;
    }
    state.clear_error();
    parts.follow_progress(state, app.desktop_path.clone(), progress.clone());
    let app_for_update = app.clone();
    let id = app.desktop_path.clone();
    let state_for_done = Rc::downgrade(state);
    let parent = parent.map(|window| window.downgrade());
    let download_progress = progress.clone();
    dialog_util::run_async_unfinished(
        move || {
            prepare_update(&app_for_update, &release, &|p| {
                if let Ok(mut current) = download_progress.lock() {
                    *current = Some(p);
                }
            })
        },
        move |result| {
            let Some(state) = state_for_done.upgrade() else {
                return;
            };
            let staged = match result.and_then(|r| r) {
                Ok(PreparedUpdate::Installed(app)) => {
                    return finish_update(&state, &id, Ok(Some(app)));
                }
                Ok(PreparedUpdate::NeedsRuntimeConsent(staged)) => staged,
                Err(message) => return finish_update(&state, &id, Err(message)),
            };
            let Some(parent) = parent.and_then(|parent| parent.upgrade()) else {
                return finish_update(&state, &id, Ok(None));
            };
            let ask = gtk::AlertDialog::builder()
                .modal(true)
                .message("Run this AppImage update?")
                .detail(staged.detail())
                .buttons(["Cancel", "Run and Update"])
                .cancel_button(0)
                .default_button(0)
                .build();
            ask.choose(Some(&parent), gio::Cancellable::NONE, move |choice| {
                let Some(state) = state_for_done.upgrade() else {
                    return;
                };
                if choice.ok() != Some(1) {
                    return finish_update(&state, &id, Ok(None));
                }
                if let Ok(mut current) = progress.lock() {
                    *current = Some(UpdateProgress::Installing);
                }
                dialog_util::run_async_unfinished(
                    move || staged.install_with_runtime_consent(),
                    move |result| {
                        if let Some(state) = state_for_done.upgrade() {
                            finish_update(&state, &id, result.and_then(|r| r).map(Some));
                        }
                    },
                );
            });
        },
    );
}

fn connect_remove(state: &Rc<State>, parts: &CardParts, app: &AppImageApp) {
    let state = Rc::downgrade(state);
    let weak_parts = parts.downgrade();
    let app = app.clone();
    parts.remove.connect_clicked(move |button| {
        let Some(state) = state.upgrade() else { return };
        if state.busy.get(&app.desktop_path).is_some() {
            state.show_busy(&app.name);
            return;
        }
        let parent = button.root().and_downcast::<gtk::Window>();
        let state = Rc::downgrade(&state);
        let weak_parts = weak_parts.clone();
        let app = app.clone();
        let name = app.name.clone();
        let ask = Confirm {
            title: "Remove AppImage?",
            body: &[
                Line::Text(
                    "The AppImage file, its desktop entry, and its icon will be moved to the \
                     trash.",
                ),
                Line::Detail(&name),
            ],
            action: "Remove",
            destructive: true,
        };
        confirm(parent.as_ref(), &ask, move |confirmed| {
            if !confirmed {
                return;
            }
            let Some(state) = state.upgrade() else { return };
            // An update may have started while the dialog was open.
            if !state.busy.claim(&app.desktop_path, Busy::Removing) {
                state.show_busy(&app.name);
                return;
            }
            // A running check's result would describe a removed app.
            state.checks.borrow_mut().forget(&app.desktop_path);
            if let Some(parts) = state.card_for(&app).or_else(|| weak_parts.upgrade()) {
                parts.set_removing();
            }
            let app = app.clone();
            let id = app.desktop_path.clone();
            let state_for_done = Rc::downgrade(&state);
            // `remove` (trashing the desktop entry, icon and AppImage
            // file) runs `gio trash` subprocesses — off the main thread
            // for the same reason Add is.
            dialog_util::run_async_unfinished(
                move || crate::backend::appimage::remove(&app),
                move |result| {
                    let Some(state) = state_for_done.upgrade() else {
                        return;
                    };
                    state.busy.release(&id);
                    state.checks.borrow_mut().forget(&id);
                    match result.and_then(|r| r) {
                        Ok(()) => state.clear_error(),
                        Err(message) => state.show_error(&message),
                    }
                    state.reload();
                },
            );
        });
    });
}

struct Inner {
    widget: gtk::Box,
    // Never read: held so the cards' shared state (and the store in it)
    // lives as long as the page; the cards only hold it weakly.
    #[allow(dead_code)]
    state: Rc<State>,
    // Also keeps the view alive: its own handlers only hold it weakly.
    hub: HubView,
    /// Switches to the Find view, which holds the search.
    find_button: gtk::ToggleButton,
}

#[derive(Clone)]
pub struct AppImagePage {
    inner: Rc<Inner>,
}

impl AppImagePage {
    pub fn new(store: AppImageStore) -> Self {
        let page = Self::build(store);
        page.inner.state.reload();
        page
    }

    fn build(store: AppImageStore) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.set_margin_start(12);
        widget.set_margin_end(12);
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        // Installed AppImages, or the AppImageHub search.
        let views = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        views.add_css_class("linked");
        let installed_button = gtk::ToggleButton::with_label("Installed");
        let find_button = gtk::ToggleButton::with_label("Find");
        find_button.set_group(Some(&installed_button));
        installed_button.set_active(true);
        views.append(&installed_button);
        views.append(&find_button);
        toolbar.append(&views);
        let add_button = gtk::Button::with_label("Add AppImage…");
        add_button.add_css_class("suggested-action");
        toolbar.append(&add_button);
        let status_label = gtk::Label::new(None);
        status_label.set_visible(false);
        status_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        toolbar.append(&status_label);
        widget.append(&toolbar);

        let result_stack = gtk::Stack::new();
        result_stack.set_vexpand(true);
        let foreign_section = gtk::Box::new(gtk::Orientation::Vertical, 8);
        foreign_section.set_margin_top(18);
        foreign_section.set_visible(false);
        let foreign_title = crate::ui::store_parts::heading("Not managed by Caerus");
        foreign_section.append(&foreign_title);
        let foreign_note = gtk::Label::new(Some(
            "AppImages set up by another tool or by hand, found in ~/Applications, \
             ~/AppImages, ~/.local/bin, ~/Downloads and your menu entries. \
             Managing one with Caerus gives it updates and launch options.",
        ));
        foreign_note.set_xalign(0.0);
        foreign_note.set_wrap(true);
        foreign_note.add_css_class("dim-label");
        foreign_section.append(&foreign_note);
        let foreign_rows = gtk::ListBox::new();
        foreign_rows.set_selection_mode(gtk::SelectionMode::None);
        foreign_rows.add_css_class("boxed-list");
        foreign_section.append(&foreign_rows);

        let state = Rc::new(State {
            store: store.clone(),
            status_label,
            reload_request: Cell::new(0),
            busy: BusyIds::default(),
            checks: RefCell::default(),
            cards: RefCell::default(),
            foreign: RefCell::default(),
            foreign_section: foreign_section.clone(),
            foreign_rows,
            result_stack: result_stack.clone(),
        });

        {
            let state = Rc::downgrade(&state);
            add_button.connect_clicked(move |button| {
                let parent = button.root().and_downcast::<gtk::Window>();
                let dialog = gtk::FileDialog::new();
                dialog.set_title("Add AppImage");
                let filter = gtk::FileFilter::new();
                // Case-insensitive: `.appimage` names are common too.
                filter.add_suffix("AppImage");
                filter.set_name(Some("AppImage files"));
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));

                let state = state.clone();
                let button = button.clone();
                dialog.open(parent.as_ref(), gio::Cancellable::NONE, move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    check_before_add(button, state, path);
                });
            });
        }

        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_vexpand(true);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        empty.append(&gtk::Label::new(Some("No AppImages integrated yet")));
        result_stack.add_named(&empty, Some("empty"));

        let cards = crate::ui::store_parts::grid(3);
        cards.set_margin_top(4);
        {
            let state = Rc::downgrade(&state);
            cards.bind_model(Some(&store.list()), move |item| {
                let app = app_of(item);
                match state.upgrade() {
                    Some(state) => card(&state, app),
                    None => gtk::Box::new(gtk::Orientation::Vertical, 0).upcast(),
                }
            });
        }
        let installed_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        installed_box.append(&cards);
        installed_box.append(&foreign_section);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_child(Some(&installed_box));
        result_stack.add_named(&scroller, Some("list"));
        let list = store.list();
        state.update_view();

        let hub = {
            let state_for_install = Rc::downgrade(&state);
            let state_for_open = Rc::downgrade(&state);
            let installed_button = installed_button.downgrade();
            HubView::new(
                move || {
                    if let Some(state) = state_for_install.upgrade() {
                        state.reload();
                    }
                },
                move |app: &AppImageApp| {
                    let (Some(state), Some(installed_button)) =
                        (state_for_open.upgrade(), installed_button.upgrade())
                    else {
                        return;
                    };
                    installed_button.set_active(true);
                    // The card shows the listed copy of this install.
                    let listed = apps_of(&state.store.list())
                        .into_iter()
                        .find(|listed| listed.desktop_path == app.desktop_path);
                    if let Some(parts) = listed.and_then(|listed| state.card_for(&listed)) {
                        parts.launch.grab_focus();
                    }
                },
            )
        };
        hub.set_integrated(apps_of(&list));
        let views_stack = gtk::Stack::new();
        views_stack.set_vexpand(true);
        views_stack.add_named(&result_stack, Some("installed"));
        views_stack.add_named(hub.widget(), Some("find"));
        widget.append(&views_stack);
        {
            let views_stack = views_stack.downgrade();
            let add_button = add_button.downgrade();
            let hub = hub.downgrade();
            find_button.connect_toggled(move |button| {
                let (Some(views_stack), Some(add_button)) =
                    (views_stack.upgrade(), add_button.upgrade())
                else {
                    return;
                };
                let find = button.is_active();
                views_stack.set_visible_child_name(if find { "find" } else { "installed" });
                add_button.set_visible(!find);
                if let (true, Some(hub)) = (find, hub.upgrade()) {
                    hub.activate();
                }
            });
        }
        {
            let hub = hub.downgrade();
            list.connect_items_changed(move |list, _, _, _| {
                if let Some(hub) = hub.upgrade() {
                    hub.set_integrated(apps_of(list));
                }
            });
        }

        {
            // Weak: the list owns this handler, and result_stack owns the
            // FlowBox bound to the list — a strong capture would keep the
            // whole page alive after it's dropped.
            let state = Rc::downgrade(&state);
            list.connect_items_changed(move |_, _, _, _| {
                if let Some(state) = state.upgrade() {
                    state.update_view();
                }
            });
        }

        Self {
            inner: Rc::new(Inner {
                widget,
                state,
                hub,
                find_button,
            }),
        }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.inner.hub.set_narrow(narrow);
    }

    /// Goes back a page or clears the search in the Find view; false on the
    /// Installed view or when there was nothing to do.
    pub fn handle_escape(&self) -> bool {
        self.inner.find_button.is_active() && self.inner.hub.handle_escape()
    }

    pub fn focus_search(&self) {
        self.inner.find_button.set_active(true);
        self.inner.hub.focus_search();
    }

    /// Opens a fixture app in the Find view, whose pages it returns.
    #[cfg(test)]
    pub fn open_app_for_test(&self) -> gtk::Stack {
        self.inner.hub.hold_catalogue();
        self.inner.find_button.set_active(true);
        self.inner.hub.open_app_for_test()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn search_keys_switch_to_find_and_leave_installed_alone() {
        crate::ui::run_on_gtk_thread(|| {
            let page = AppImagePage::build(AppImageStore::new());
            page.inner.hub.hold_catalogue();
            let window = gtk::Window::new();
            window.set_child(Some(page.widget()));
            window.present();
            assert!(!page.handle_escape());
            assert!(!page.inner.find_button.is_active());
            page.focus_search();
            assert!(page.inner.find_button.is_active());
            let search = gtk::prelude::GtkWindowExt::focus(&window)
                .and_then(|w| w.ancestor(gtk::SearchEntry::static_type()))
                .and_downcast::<gtk::SearchEntry>()
                .expect("the search entry did not take the focus");

            // Esc on Installed leaves the search typed in Find alone.
            search.set_text("krita");
            page.inner.find_button.set_active(false);
            assert!(!page.handle_escape());
            assert_eq!(search.text(), "krita");
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn dropping_the_page_releases_its_model_and_widgets() {
        crate::ui::run_on_gtk_thread(|| {
            let store = AppImageStore::new();
            let list = store.list();
            list.remove_all();
            // A bound row, so the row handlers' captures are exercised too.
            list.append(&AppImageAppObject::new(AppImageApp {
                name: "Fixture".into(),
                desktop_path: "/nonexistent/fixture.desktop".into(),
                appimage_path: "/nonexistent/Fixture.AppImage".into(),
                ..Default::default()
            }));
            let weak = list.downgrade();
            let page = AppImagePage::build(store);
            let window = gtk::Window::new();
            window.set_default_size(600, 300);
            window.set_child(Some(page.widget()));
            window.present();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !has_button(page.widget(), "Check for Updates")
                && std::time::Instant::now() < deadline
            {
                context.iteration(false);
            }
            assert!(
                has_button(page.widget(), "Check for Updates"),
                "the row was never set up, so its handlers weren't exercised"
            );
            window.destroy();
            drop(window);
            drop(page);
            drop(list);
            while context.iteration(false) {}
            assert!(
                weak.upgrade().is_none(),
                "the AppImage page keeps its model and widget tree alive after drop"
            );
        });
    }

    fn github_app(path: &str, version: &str) -> AppImageApp {
        AppImageApp {
            name: "App".into(),
            desktop_path: "/apps/app-appimage.desktop".into(),
            appimage_path: path.into(),
            update_source: "github:me/app@latest:*.AppImage".into(),
            version: version.into(),
            ..Default::default()
        }
    }

    fn found(tag: &str) -> UpdateCheck {
        UpdateCheck::Available(Release {
            tag: tag.into(),
            download_url: format!("https://example.com/{tag}.AppImage"),
            revision: String::new(),
            sha256: None,
            size: None,
        })
    }

    #[test]
    fn a_late_check_never_reaches_an_app_installed_under_the_same_name() {
        let mut checks = Checks::default();
        let old = github_app("/apps/app-appimage.appimage", "v1");
        let request = checks.begin(&old);
        // Removed while the check runs, then a same-named AppImage added:
        // the same desktop path, a different install.
        checks.forget(&old.desktop_path);
        let new = github_app("/apps/app-appimage.appimage", "v5");
        assert!(!checks.finish(&old, request, found("v2")));
        assert_eq!(checks.status(&new), None);
        assert_eq!(checks.release(&new), None, "no Update from the old result");
    }

    #[test]
    fn a_result_is_offered_only_to_the_install_it_was_checked_for() {
        let mut checks = Checks::default();
        let app = github_app("/apps/a.appimage", "v1");
        let request = checks.begin(&app);
        assert_eq!(checks.status(&app), Some(CheckStatus::Running(request)));
        assert_eq!(checks.release(&app), None, "no Update while checking");
        assert!(checks.finish(&app, request, found("v2")));
        assert_eq!(checks.release(&app).unwrap().tag, "v2");
        // The same path now holding another version (updated elsewhere).
        let other = github_app("/apps/a.appimage", "v2");
        assert_eq!(checks.release(&other), None);
    }

    #[test]
    fn only_the_newest_check_for_an_app_is_kept() {
        let mut checks = Checks::default();
        let app = github_app("/apps/a.appimage", "v1");
        let first = checks.begin(&app);
        let second = checks.begin(&app);
        assert!(checks.finish(&app, second, found("v3")));
        assert!(!checks.finish(&app, first, UpdateCheck::CheckFailed("x".into())));
        assert_eq!(checks.release(&app).unwrap().tag, "v3");
    }

    /// Renders the page with cards in each state to
    /// `$CAERUS_SCREENSHOT_DIR/appimage-page.png` for a visual check.
    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn screenshot_cards() {
        let Some(dir) = std::env::var_os("CAERUS_SCREENSHOT_DIR") else {
            return;
        };
        crate::ui::run_on_gtk_thread(|| {
            use crate::backend::appimage_update::Release;
            let icons = crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share")
                .unwrap()
                .join("icons/hicolor");
            let some_icon = ["scalable/apps", "256x256/apps", "128x128/apps"]
                .iter()
                .filter_map(|d| std::fs::read_dir(icons.join(d)).ok())
                .flatten()
                .flatten()
                .map(|e| e.path())
                .next();
            let me = std::env::current_exe().unwrap();
            let fixture = |name: &str, version: &str, source: &str, icon: bool| AppImageApp {
                name: name.into(),
                desktop_path: format!("/nonexistent/{name}.desktop").into(),
                appimage_path: me.clone(),
                icon_path: if icon { some_icon.clone() } else { None },
                update_source: source.into(),
                version: version.into(),
                revision: String::new(),
                launch: Default::default(),
                identity: crate::backend::appimage::InstallIdentity::for_fixture(&me),
            };
            let store = AppImageStore::new();
            let list = store.list();
            list.remove_all();
            let page = AppImagePage::build(store);
            let state = page.inner.state.clone();
            let release = Release {
                tag: "v2.1.0".into(),
                download_url: "https://example.com/a.AppImage".into(),
                revision: String::new(),
                sha256: None,
                size: Some(120 << 20),
            };
            let apps = [
                fixture(
                    "VectorCraft",
                    "v0.25.1",
                    "github:a/vectorcraft@latest:*.AppImage",
                    true,
                ),
                fixture(
                    "Updating App",
                    "v1.0.0",
                    "github:a/b@latest:*.AppImage",
                    true,
                ),
                fixture("Plain Tool", "", "", false),
                AppImageApp {
                    appimage_path: "/nonexistent/Gone.AppImage".into(),
                    identity: Default::default(),
                    ..fixture("Gone App", "1.0", "", false)
                },
            ];
            for (app, check) in [
                (&apps[0], UpdateCheck::Available(release.clone())),
                (&apps[2], UpdateCheck::NoSource),
            ] {
                let mut checks = state.checks.borrow_mut();
                let request = checks.begin(app);
                checks.finish(app, request, check);
            }
            let progress: SharedProgress =
                Arc::new(Mutex::new(Some(UpdateProgress::Downloading {
                    downloaded: 48 << 20,
                    total: Some(120 << 20),
                })));
            state
                .busy
                .claim(&apps[1].desktop_path, Busy::Updating(progress));
            for app in apps {
                list.append(&AppImageAppObject::new(app));
            }
            state.foreign.replace(vec![
                ForeignAppImage {
                    path: "/home/me/AppImages/tiled.appimage".into(),
                    name: "Tiled".into(),
                    icon: Some("accessories-text-editor".into()),
                    ..ForeignAppImage::default()
                },
                ForeignAppImage {
                    path: "/home/me/Applications/ladybird-2026.48.1-Linux-x86_64.AppImage".into(),
                    name: "Ladybird".into(),
                    ..ForeignAppImage::default()
                },
            ]);
            render_foreign(&state);
            state.update_view();
            let window = gtk::Window::new();
            let css = gtk::CssProvider::new();
            css.load_from_string(include_str!("style.css"));
            gtk::style_context_add_provider_for_display(
                &WidgetExt::display(&window),
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            window.set_default_size(1180, 1320);
            window.set_child(Some(page.widget()));
            window.present();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
            while std::time::Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let snapshot = gtk::Snapshot::new();
            gtk::WidgetPaintable::new(Some(&window)).snapshot(
                &snapshot,
                f64::from(window.width()),
                f64::from(window.height()),
            );
            let node = snapshot.to_node().unwrap();
            let dir = PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            window
                .renderer()
                .unwrap()
                .render_texture(&node, None)
                .save_to_png(dir.join("appimage-page.png"))
                .unwrap();
            window.destroy();
        });
    }

    fn has_button(widget: &gtk::Widget, label: &str) -> bool {
        if widget
            .downcast_ref::<gtk::Button>()
            .is_some_and(|b| b.label().as_deref() == Some(label))
        {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            if has_button(&c, label) {
                return true;
            }
            child = c.next_sibling();
        }
        false
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_update_without_a_digest_asks_before_downloading() {
        crate::ui::run_on_gtk_thread(|| {
            for (sha256, starts) in [(None, false), (Some("ab".to_string()), true)] {
                let me = std::env::current_exe().unwrap();
                let app = AppImageApp {
                    name: "App".into(),
                    desktop_path: "/nonexistent/app.desktop".into(),
                    appimage_path: me.clone(),
                    update_source: "github:a/b@latest:*.AppImage".into(),
                    version: "v1".into(),
                    identity: crate::backend::appimage::InstallIdentity::for_fixture(&me),
                    ..Default::default()
                };
                let store = AppImageStore::new();
                let list = store.list();
                list.remove_all();
                let page = AppImagePage::build(store);
                let state = page.inner.state.clone();
                let release = Release {
                    tag: "v2".into(),
                    // Refused by curl's protocol list: nothing is fetched.
                    download_url: "file:///nonexistent/a.AppImage".into(),
                    revision: String::new(),
                    sha256,
                    size: None,
                };
                {
                    let mut checks = state.checks.borrow_mut();
                    let request = checks.begin(&app);
                    checks.finish(&app, request, UpdateCheck::Available(release));
                }
                list.append(&AppImageAppObject::new(app.clone()));
                let card = state.card_for(&app).expect("the app has a card");
                card.update.emit_clicked();
                assert_eq!(state.busy.get(&app.desktop_path).is_some(), starts);
            }
        });
    }
}
