//! Flatpaks as a source of Discover: the apps of one installation, the actions
//! their pages offer, and the choice of installation and remotes.
use super::discover_items::{category_of, Entry, FlatpakKey, Icon, Offer, OfferKey};
use super::store_parts::{tile, AppPage, PAGE_ICON};
use crate::backend::flatpak::{
    install_command, remove_command, update_command, FlatpakApp, FlatpakAppObject, FlatpakStore,
};
use crate::backend::flatpak_appstream::AppMeta;
use crate::backend::flatpak_session::{FlatpakScope, FlatpakSession};
use crate::backend::session::Session;
use crate::ui::apply_dialog;
use crate::ui::dialog_util::{confirm, Confirm, Line};
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const FLATHUB_URL: &str = "https://flathub.org/repo/flathub.flatpakrepo";
/// How many apps "New & Updated" shows.
const RECENT: usize = 12;

/// Resolves the session to use for the current scope. User scope always
/// gets a fresh, unprivileged `FlatpakSession` (no persistent process, per
/// its own doc comment); system scope reuses the app's shared privileged
/// session, which now recognizes the FLATPAK_* verbs caerus-helper added.
pub fn session_for_scope(scope: FlatpakScope, system_session: &Rc<dyn Session>) -> Rc<dyn Session> {
    match scope {
        FlatpakScope::User => Rc::new(FlatpakSession::new(FlatpakScope::User)),
        FlatpakScope::System => system_session.clone(),
    }
}

/// A linked pair of toggle buttons for picking user vs. system scope,
/// shared (by construction, not just by value) between Discover
/// and the remote manager dialog via the same `Rc<Cell<FlatpakScope>>`.
pub fn scope_toggle_row(
    scope: &Rc<Cell<FlatpakScope>>,
    on_toggle: impl Fn(FlatpakScope) + 'static,
) -> (gtk::Box, gtk::ToggleButton, gtk::ToggleButton) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    let user_btn = gtk::ToggleButton::with_label("User");
    let system_btn = gtk::ToggleButton::with_label("System");
    // A GTK radio group, not independent toggles: it's GTK itself that
    // keeps exactly one of the two active, including refusing to let the
    // active button be clicked off. Manually mirroring that with
    // `set_active(false)` calls inside each `connect_toggled` handler let
    // the user turn both buttons off (clicking the already-active one
    // toggles it off, and the guard below only acts `if btn.is_active()`),
    // leaving the scope `Cell` out of sync with what the UI showed.
    system_btn.set_group(Some(&user_btn));
    user_btn.set_active(scope.get() == FlatpakScope::User);
    system_btn.set_active(scope.get() == FlatpakScope::System);

    let on_toggle: Rc<dyn Fn(FlatpakScope)> = Rc::new(on_toggle);
    {
        let scope = scope.clone();
        let on_toggle = on_toggle.clone();
        user_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::User);
                on_toggle(FlatpakScope::User);
            }
        });
    }
    {
        let scope = scope.clone();
        system_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::System);
                on_toggle(FlatpakScope::System);
            }
        });
    }
    row.append(&user_btn);
    row.append(&system_btn);
    (row, user_btn, system_btn)
}

struct GuardHooks {
    try_begin: Box<dyn Fn() -> bool>,
    end: Box<dyn Fn()>,
}

/// Serializes system-scope Flatpak actions with the window's own package
/// actions. Both run through the one shared privileged session, so a
/// Flatpak action started during a sync (even the silent launch sync) or a
/// transaction would queue behind it while its progress dialog showed the
/// other job's output. The window installs hooks that refuse to start
/// while it is busy and mark it busy while a system action runs.
/// User-scope actions use their own unprivileged session and skip this.
#[derive(Clone, Default)]
pub struct SystemActionGuard {
    hooks: Rc<RefCell<Option<GuardHooks>>>,
}

impl SystemActionGuard {
    /// `try_begin` returns whether an action may start now (and, if so,
    /// marks the window busy); `end` clears that busy state.
    pub fn install(&self, try_begin: impl Fn() -> bool + 'static, end: impl Fn() + 'static) {
        self.hooks.replace(Some(GuardHooks {
            try_begin: Box::new(try_begin),
            end: Box::new(end),
        }));
    }

    fn begin(&self) -> bool {
        self.hooks
            .borrow()
            .as_ref()
            .is_none_or(|hooks| (hooks.try_begin)())
    }

    fn end(&self) {
        if let Some(hooks) = self.hooks.borrow().as_ref() {
            (hooks.end)();
        }
    }
}

/// Runs Flatpak `commands` in `scope` with a progress dialog. System scope
/// goes through `guard` first and does nothing if the window is busy.
pub fn run_flatpak(
    parent: Option<&gtk::Window>,
    scope: FlatpakScope,
    system_session: &Rc<dyn Session>,
    guard: &SystemActionGuard,
    commands: &[String],
    title: &str,
    done: impl Fn(bool) + 'static,
) {
    let system = scope == FlatpakScope::System;
    if system && !guard.begin() {
        return;
    }
    let session = session_for_scope(scope, system_session);
    let guard = guard.clone();
    let ended = Cell::new(false);
    apply_dialog::run_recorded(parent, &session, commands, title, move |success| {
        if system && !ended.replace(true) {
            guard.end();
        }
        done(success);
    });
}

fn key(app: &FlatpakApp) -> FlatpakKey {
    FlatpakKey {
        id: app.id.clone(),
        arch: app.arch.clone(),
        branch: app.branch.clone(),
        remote: app.remote.clone(),
    }
}

/// A detail from the AppStream data, when there is one.
fn detail(app: &FlatpakApp, get: fn(&AppMeta) -> &String) -> Option<&str> {
    app.meta
        .as_deref()
        .map(|meta| get(meta).as_str())
        .filter(|text| !text.is_empty())
}

fn display_name(app: &FlatpakApp) -> &str {
    if app.name.is_empty() {
        detail(app, |meta| &meta.name).unwrap_or(&app.id)
    } else {
        &app.name
    }
}

fn entry(app: &FlatpakApp) -> Entry {
    let meta = app.meta.as_deref();
    Entry {
        name: display_name(app).to_string(),
        developer: detail(app, |meta| &meta.developer)
            .unwrap_or(&app.remote)
            .to_string(),
        summary: detail(app, |meta| &meta.summary)
            .unwrap_or(&app.id)
            .to_string(),
        category: category_of(meta.map_or(&[], |meta| &meta.categories)),
        icon: Icon::Flatpak {
            id: app.id.clone(),
            file: meta.and_then(|meta| meta.icon.clone()),
        },
        offers: vec![Offer {
            key: OfferKey::Flatpak(key(app)),
            installed: app.installed,
            chip: app.installed.then_some(("Installed", "chip-ok")),
        }],
    }
}

/// What the line above Discover's pages says, and whether it is an error.
fn status(store: &FlatpakStore) -> Option<(String, bool)> {
    let apps = store.list().n_items();
    if store.loading() {
        return (apps == 0).then(|| ("Loading Flatpak apps…".to_string(), false));
    }
    if let Some(error) = store.error() {
        return Some((error, true));
    }
    let warnings = store.warnings();
    (!warnings.is_empty()).then(|| {
        let text = "Some remotes could not be listed; their apps are missing below.";
        (format!("{text}\n{}", warnings.join("\n")), false)
    })
}

pub struct FlatpakSource {
    store: FlatpakStore,
    scope: Rc<Cell<FlatpakScope>>,
    session: Rc<dyn Session>,
    guard: SystemActionGuard,
    status: gtk::Box,
    tools: gtk::Box,
}

impl FlatpakSource {
    pub fn new(
        store: FlatpakStore,
        session: Rc<dyn Session>,
        scope: Rc<Cell<FlatpakScope>>,
    ) -> Rc<Self> {
        let source = Rc::new(Self {
            store,
            scope,
            session,
            guard: SystemActionGuard::default(),
            status: gtk::Box::new(gtk::Orientation::Horizontal, 12),
            tools: gtk::Box::new(gtk::Orientation::Horizontal, 12),
        });
        source.build_status();
        source.build_tools();
        source
    }

    fn build_status(self: &Rc<Self>) {
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_selectable(true);
        label.set_hexpand(true);
        self.status.append(&label);
        let retry = gtk::Button::with_label("Retry");
        retry.set_valign(gtk::Align::Center);
        self.status.append(&retry);
        let weak = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(source) = weak.upgrade() {
                source.store.load_async();
            }
        });
        let weak = Rc::downgrade(self);
        let update = move || {
            let Some(source) = weak.upgrade() else { return };
            let status = status(&source.store);
            source.status.set_visible(status.is_some());
            let (text, error) = status.unwrap_or_default();
            label.set_text(&text);
            retry.set_visible(error);
        };
        update();
        self.store.connect_update(update);
    }

    fn build_tools(self: &Rc<Self>) {
        self.tools.append(&gtk::Label::new(Some("Flatpaks for")));
        let store = self.store.downgrade();
        let (row, user, system) = scope_toggle_row(&self.scope, move |scope| {
            if let Some(store) = store.upgrade() {
                store.set_scope(scope);
            }
        });
        self.tools.append(&row);
        let remotes = gtk::Button::with_label("Manage Remotes");
        self.tools.append(&remotes);
        let weak = Rc::downgrade(self);
        remotes.connect_clicked(move |button| {
            let Some(source) = weak.upgrade() else { return };
            let parent = button.root().and_downcast::<gtk::Window>();
            let store = source.store.clone();
            let (user, system) = (user.clone(), system.clone());
            crate::ui::flatpak_remotes::show(
                parent.as_ref(),
                source.session.clone(),
                source.guard.clone(),
                source.scope.clone(),
                move || store.load_async(),
                move |scope| {
                    // The buttons' own handler then switches the store.
                    user.set_active(scope == FlatpakScope::User);
                    system.set_active(scope == FlatpakScope::System);
                },
            );
        });
        let flathub = gtk::Button::with_label("Add Flathub");
        self.tools.append(&flathub);
        let weak = Rc::downgrade(self);
        flathub.connect_clicked(move |button| {
            if let Some(source) = weak.upgrade() {
                let command = format!("FLATPAK_REMOTE_ADD flathub {FLATHUB_URL}");
                source.run(button, command, "Adding Flathub");
            }
        });
        let weak = Rc::downgrade(self);
        let update = move || {
            if let Some(source) = weak.upgrade() {
                let store = &source.store;
                let empty = store.list().n_items() == 0;
                flathub.set_visible(empty && !store.loading() && store.error().is_none());
            }
        };
        update();
        self.store.connect_update(update);
    }

    /// The line that tells what is loading or failed; hidden otherwise.
    pub fn status(&self) -> &gtk::Box {
        &self.status
    }

    /// The choice of installation, and its remotes.
    pub fn tools(&self) -> &gtk::Box {
        &self.tools
    }

    /// `changed` runs whenever a load starts or ends.
    pub fn connect_changed(&self, changed: impl Fn() + 'static) {
        self.store.connect_update(changed);
    }

    /// Installs the window's busy-state hooks for system-scope actions
    /// (see `SystemActionGuard`).
    pub fn guard_system_actions(
        &self,
        try_begin: impl Fn() -> bool + 'static,
        end: impl Fn() + 'static,
    ) {
        self.guard.install(try_begin, end);
    }

    fn apps(&self) -> impl Iterator<Item = FlatpakApp> {
        let list = self.store.list();
        (0..list.n_items())
            .filter_map(move |i| list.item(i).and_downcast::<FlatpakAppObject>())
            .map(|app| app.app())
    }

    /// One entry for each app, remote and branch; `merge` joins them.
    pub fn entries(&self) -> Vec<Entry> {
        let mut apps: Vec<_> = self.apps().collect();
        // The first listed is the one preselected: never a beta before stable.
        apps.sort_by_key(|app| app.branch != "stable");
        apps.iter().map(entry).collect()
    }

    /// The newest releases that are not installed, the newest first.
    pub fn recent(&self) -> Vec<OfferKey> {
        let mut recent: Vec<_> = self
            .apps()
            .filter(|app| !app.installed)
            .filter_map(|app| {
                let meta = app.meta.as_deref()?;
                (meta.release_time > 0 && meta.icon.is_some())
                    .then(|| (meta.release_time, OfferKey::Flatpak(key(&app))))
            })
            .collect();
        recent.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        // Branches and remotes of one app share a card.
        let mut ids = std::collections::HashSet::new();
        recent.retain(|(_, key)| match key {
            OfferKey::Flatpak(key) => ids.insert(key.id.clone()),
            _ => false,
        });
        recent.truncate(RECENT);
        recent.into_iter().map(|(_, key)| key).collect()
    }

    /// Fills the page of `wanted`; false, leaving the page alone, when it is
    /// gone.
    pub(super) fn fill(self: &Rc<Self>, page: &AppPage, wanted: &FlatpakKey) -> bool {
        let Some(app) = self.apps().find(|app| key(app) == *wanted) else {
            return false;
        };
        let shown = entry(&app);
        page.clear();
        super::discover::set_entry_icon(&page.icon, PAGE_ICON, &shown);
        page.name.set_text(&shown.name);
        page.developer.set_text(&shown.developer);
        page.summary.set_text(&shown.summary);
        page.set_chip(shown.offers[0].chip);
        let description = detail(&app, |meta| &meta.description);
        page.description.set_visible(description.is_some());
        page.description.set_text(description.unwrap_or_default());
        self.add_actions(page, &app);
        add_tiles(page, &app);
        let links = app.meta.as_deref().map_or(&[][..], |meta| &meta.links);
        let links: Vec<_> = links
            .iter()
            .map(|(kind, url)| (url.as_str(), kind.label()))
            .collect();
        page.set_links(&links);
        true
    }

    fn add_actions(self: &Rc<Self>, page: &AppPage, app: &FlatpakApp) {
        if app.installed {
            let command = update_command(app);
            self.add_action(page, "Update", "suggested-action", move |source, button| {
                source.run(button, command.clone(), "Updating Flatpak App");
            });
            let app = app.clone();
            self.add_action(
                page,
                "Remove",
                "destructive-action",
                move |source, button| source.confirm_removal(button, &app),
            );
        } else {
            page.set_note(
                match self.scope.get() {
                    FlatpakScope::User => "Installs for your user only. No password needed.",
                    FlatpakScope::System => {
                        "Installs for all users. Asks for an administrator password."
                    }
                },
                false,
            );
            let command = install_command(app);
            self.add_action(
                page,
                "Install Flatpak",
                "suggested-action",
                move |source, button| {
                    source.run(button, command.clone(), "Installing Flatpak App");
                },
            );
        }
    }

    fn add_action(
        self: &Rc<Self>,
        page: &AppPage,
        label: &str,
        class: &str,
        run: impl Fn(&Rc<Self>, &gtk::Button) + 'static,
    ) {
        let weak = Rc::downgrade(self);
        let button = page.add_action(label, Some(class), move |button| {
            if let Some(source) = weak.upgrade() {
                run(&source, button);
            }
        });
        // What is shown may be about to change.
        button.set_sensitive(!self.store.loading());
    }

    /// Removal starts the moment the command runs, so it asks first.
    fn confirm_removal(self: &Rc<Self>, button: &gtk::Button, app: &FlatpakApp) {
        let detail = format!(
            "{} {} ({}, from {}) and its runtime reference will be removed. Its user data is kept.",
            app.name,
            app.version,
            if app.arch.is_empty() {
                app.branch.clone()
            } else {
                format!("{} {}", app.arch, app.branch)
            },
            app.remote,
        );
        let title = format!("Remove {}?", display_name(app));
        let ask = Confirm {
            title: &title,
            body: &[Line::Text(&detail)],
            action: "Remove",
            destructive: true,
        };
        let parent = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        let button = button.clone();
        let command = remove_command(app);
        let scope = self.scope.get();
        confirm(parent.as_ref(), &ask, move |confirmed| {
            // The question was about the installation shown then.
            if let Some(source) = weak
                .upgrade()
                .filter(|source| confirmed && source.scope.get() == scope)
            {
                source.run(&button, command, "Removing Flatpak App");
            }
        });
    }

    fn run(&self, button: &gtk::Button, command: String, title: &str) {
        // A button of a page filled anew since is in no window.
        let parent = button
            .root()
            .or_else(|| self.tools.root())
            .and_downcast::<gtk::Window>();
        let store = self.store.downgrade();
        run_flatpak(
            parent.as_ref(),
            self.scope.get(),
            &self.session,
            &self.guard,
            &[command],
            title,
            move |success| {
                if let Some(store) = store.upgrade().filter(|_| success) {
                    store.load_async();
                }
            },
        );
    }
}

fn add_tiles(page: &AppPage, app: &FlatpakApp) {
    let add = |icon: &str, value: &str, caption: &str| {
        page.tiles.insert(&tile(icon, value, caption), -1);
    };
    // An installed app shows the version it has, not the remote's newest.
    let latest = detail(app, |meta| &meta.release_version);
    let (version, caption) = match (app.installed, app.version.as_str(), latest) {
        (true, installed, _) if !installed.is_empty() => (installed, "Installed version"),
        (_, _, Some(latest)) => (latest, "Latest version"),
        (_, listed, None) if !listed.is_empty() => (listed, "Version"),
        _ => ("Unknown", "Version"),
    };
    add("software-update-available-symbolic", version, caption);
    if app.installed_size > 0 {
        let size = glib::format_size(app.installed_size);
        add("drive-harddisk-symbolic", &size, "Installed size");
    }
    let source = if app.branch.is_empty() {
        app.remote.clone()
    } else {
        format!("{} · {}", app.remote, app.branch)
    };
    add("network-server-symbolic", &source, "Source");
    if let Some(license) = detail(app, |meta| &meta.license) {
        add("text-x-generic-symbolic", license, "License");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unhooked_guard_lets_actions_start() {
        assert!(SystemActionGuard::default().begin());
    }

    #[test]
    fn blocked_window_refuses_system_actions_and_never_ends_them() {
        let guard = SystemActionGuard::default();
        let ended = Rc::new(Cell::new(false));
        {
            let ended = ended.clone();
            guard.install(|| false, move || ended.set(true));
        }
        assert!(!guard.begin());
        assert!(!ended.get());
    }

    #[test]
    fn started_system_action_marks_the_window_busy_until_it_ends() {
        let guard = SystemActionGuard::default();
        let busy = Rc::new(Cell::new(false));
        {
            let begin_busy = busy.clone();
            let end_busy = busy.clone();
            guard.install(
                move || {
                    begin_busy.set(true);
                    true
                },
                move || end_busy.set(false),
            );
        }
        assert!(guard.begin());
        assert!(busy.get());
        guard.end();
        assert!(!busy.get());
    }

    #[test]
    fn an_app_without_details_still_reads_sensibly() {
        let bare = entry(&FlatpakApp {
            id: "org.example.Bare".into(),
            remote: "flathub".into(),
            ..FlatpakApp::default()
        });
        assert_eq!(bare.name, "org.example.Bare");
        assert_eq!(bare.summary, "org.example.Bare");
        assert_eq!(bare.developer, "flathub");
        assert_eq!(bare.category, "Uncategorized");
    }
}
