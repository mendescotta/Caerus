//! The AppImages page's "Find" view: search the AppImageHub catalogue and
//! install an app from its latest GitHub release.

use crate::backend::app_sections::SECTIONS;
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{
    self, cached_icon, candidate_assets, hub_section, in_section, installed_app, load_cached,
    prepare_install, product_assets, search, spotlight, today, Cached, HubApp, PreparedInstall,
    OTHER_SECTION, RESULT_LIMIT,
};
use crate::backend::appimage_update::{fetch_release, ReleaseAsset, UpdateProgress};
use crate::ui::dialog_util::{run_async, run_async_unfinished};
use crate::ui::store_parts::{
    back_button, clamped_page, clear_flow, grid, heading, set_store_columns, symbolic_or_fallback,
    tile, AppCard,
};
use crate::ui::widgets::link_or_text;
use crate::ui::workflows::{run_store_escape, store_escape_action, StoreEscape};
use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

/// An install's state, kept by `repo_key` so it survives re-rendering.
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

/// The app installed for the job `key` in this session, if any.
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
/// again after a load that left no apps or a refresh that failed, and once
/// the catalogue shown has outlived `FEED_MAX_AGE`.
fn should_load(
    loading: bool,
    attempted: bool,
    have_apps: bool,
    refresh_failed: bool,
    expired: bool,
) -> bool {
    !loading && (!attempted || !have_apps || refresh_failed || expired)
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
    #[cfg(test)]
    fn next(&mut self, live: &dyn Fn(&W) -> bool) -> Option<String> {
        self.next_with(|_, w| live(w))
    }

    /// As `next`, with `live` also told which icon the waiter was for.
    fn next_with(&mut self, live: impl Fn(&str, &W) -> bool) -> Option<String> {
        while self.running < self.limit {
            let key = self.pending.pop_front()?;
            let waiters = self.waiting.get_mut(&key)?;
            waiters.retain(|w| live(&key, w));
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

/// An install job's key: the repository and the feed entry, since one
/// repository can publish several of the feed's products.
fn repo_key(app: &HubApp) -> Option<String> {
    app.github.as_ref().map(|(owner, repo)| {
        format!(
            "{}/{}#{}",
            owner.to_lowercase(),
            repo.to_lowercase(),
            app.name
        )
    })
}

/// The names of the feed entries sharing `app`'s repository, `app`'s own
/// included.
fn products(inner: &Inner, app: &HubApp) -> Vec<String> {
    let apps = inner.apps.borrow();
    let mut names: Vec<String> = apps
        .iter()
        .filter(|other| appimage_hub::same_repo(other, app))
        .map(|other| other.name.clone())
        .collect();
    if !names.contains(&app.name) {
        names.push(app.name.clone());
    }
    names
}

struct Inner {
    widget: gtk::Box,
    entry: gtk::SearchEntry,
    /// The search `entry` last reported, trimmed and lowercased.
    reported: RefCell<String>,
    /// "explore" (landing page), "results" (the search's card grid),
    /// "category" (one section's card grid) or "app" (one app's page).
    stack: gtk::Stack,
    explore: Explore,
    /// The section the category page shows.
    category: Cell<&'static str>,
    category_title: gtk::Label,
    category_count: gtk::Label,
    /// The category page's apps, as `BoxedAnyObject`s holding `GridItem`s.
    category_apps: gio::ListStore,
    /// The page the app page's back button returns to.
    app_return: Cell<&'static str>,
    results_title: gtk::Label,
    status: gtk::Label,
    /// The current search's apps, as `BoxedAnyObject`s holding `GridItem`s.
    results: gio::ListStore,
    page: AppPage,
    /// The app the app page shows.
    current: RefCell<Option<HubApp>>,
    apps: RefCell<Rc<Vec<HubApp>>>,
    integrated: RefCell<Vec<AppImageApp>>,
    /// A load of the catalogue has been started at least once.
    attempted: Cell<bool>,
    loading: Cell<bool>,
    refresh_error: RefCell<Option<String>>,
    /// When the catalogue shown stops being fresh; `None` until a fresh
    /// one is loaded.
    fresh_until: Cell<Option<Instant>>,
    jobs: RefCell<HashMap<String, Job>>,
    /// Bumped whenever the app page starts following an install, so only
    /// the newest of its progress timers keeps running.
    follow_generation: Cell<u64>,
    icons: RefCell<IconQueue<glib::WeakRef<gtk::Image>>>,
    /// Icons already loaded, by feed icon path, so rebinding a card neither
    /// downloads nor decodes them again.
    textures: RefCell<HashMap<String, gtk::gdk::Texture>>,
    /// Icons that could not be loaded, not tried again this session.
    failed_icons: RefCell<std::collections::HashSet<String>>,
    on_installed: Box<dyn Fn()>,
    on_open: Box<dyn Fn(&AppImageApp)>,
}

/// The landing page shown while the search is empty.
struct Explore {
    installed_title: gtk::Label,
    installed: gtk::FlowBox,
    spotlight_title: gtk::Label,
    spotlight: gtk::FlowBox,
    categories: gtk::FlowBox,
}

/// Apps in the Explore page's spotlight.
const SPOTLIGHT: usize = 9;

/// One app's page, laid out like the Flatpak store's.
struct AppPage {
    icon: gtk::Image,
    name: gtk::Label,
    subtitle: gtk::Label,
    chip: gtk::Label,
    primary: gtk::Button,
    note: gtk::Label,
    progress: gtk::ProgressBar,
    description: gtk::Label,
    tiles: gtk::FlowBox,
    links: gtk::FlowBox,
}

/// Why an install stopped when no window was left to ask in.
const NO_WINDOW: &str = "Caerus needs to ask before installing, but its window is gone; try again.";

/// Icons downloaded at the same time.
const ICON_FETCHES: usize = 4;
/// Loaded icons kept in memory; past this the cache starts over.
const ICON_CACHE: usize = 400;
/// The icon shown until an app's own one has loaded, or when it has none.
const FALLBACK_ICON: &str = "application-x-executable";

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

/// The line under a card's name: its author, as Flatpak cards name the
/// developer, else its categories, else its repository.
fn card_subtitle(app: &HubApp) -> String {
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

/// The app page's info tiles: (icon, value, caption).
fn detail_tiles(app: &HubApp) -> Vec<(&'static str, String, &'static str)> {
    let source = match &app.github {
        Some((owner, repo)) => format!("GitHub · {owner}/{repo}"),
        None => "AppImageHub".to_string(),
    };
    let mut tiles = vec![("network-server-symbolic", source, "Source")];
    if let Some(license) = app.license.as_ref().filter(|l| !l.is_empty()) {
        tiles.push(("text-x-generic-symbolic", license.clone(), "License"));
    }
    if let Some(category) = app.categories.first() {
        // The section's own symbol, as on Discover's app pages.
        let section = hub_section(app);
        let icon = SECTIONS
            .iter()
            .find(|(name, ..)| *name == section)
            .map_or("view-grid-symbolic", |(_, _, icon, _)| icon);
        tiles.push((icon, category.clone(), "Category"));
    }
    tiles
}

/// What the grid models box. GTK binds a row again only when its object
/// changes, so the install state travels with the app.
#[derive(Clone)]
struct GridItem {
    app: HubApp,
    installed: bool,
}

fn grid_object(inner: &Inner, app: &HubApp) -> glib::BoxedAnyObject {
    glib::BoxedAnyObject::new(GridItem {
        app: app.clone(),
        installed: installed_for(inner, app).is_some(),
    })
}

fn grid_item(obj: &glib::Object) -> Option<GridItem> {
    obj.downcast_ref::<glib::BoxedAnyObject>()
        .and_then(|boxed| boxed.try_borrow::<GridItem>().ok().map(|item| item.clone()))
}

/// Replaces the items whose install state is out of date, and only those, so
/// the grid keeps its scroll position.
fn update_chips(model: &gio::ListStore, installed: impl Fn(&HubApp) -> bool) {
    for position in 0..model.n_items() {
        let Some(mut item) = model.item(position).as_ref().and_then(grid_item) else {
            continue;
        };
        let now = installed(&item.app);
        if item.installed != now {
            item.installed = now;
            model.splice(position, 1, &[glib::BoxedAnyObject::new(item)]);
        }
    }
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(child));
    scroller
}

fn build_app_page() -> (gtk::Box, gtk::Button, AppPage) {
    let app_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    let back = back_button("Back");
    app_box.append(&back);
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    hero.add_css_class("app-hero");
    let icon = gtk::Image::from_icon_name(FALLBACK_ICON);
    icon.set_pixel_size(128);
    icon.set_valign(gtk::Align::Center);
    hero.append(&icon);
    let identity = gtk::Box::new(gtk::Orientation::Vertical, 4);
    identity.set_hexpand(true);
    identity.set_valign(gtk::Align::Center);
    let name = gtk::Label::new(None);
    name.set_xalign(0.0);
    name.set_wrap(true);
    name.add_css_class("title-1");
    identity.append(&name);
    let subtitle = gtk::Label::new(None);
    subtitle.set_xalign(0.0);
    subtitle.set_selectable(true);
    subtitle.add_css_class("dim-label");
    identity.append(&subtitle);
    let chip = gtk::Label::new(None);
    chip.add_css_class("chip");
    chip.set_halign(gtk::Align::Start);
    chip.set_margin_top(4);
    identity.append(&chip);
    let note = gtk::Label::new(None);
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.add_css_class("caption");
    note.set_visible(false);
    identity.append(&note);
    let progress = gtk::ProgressBar::new();
    progress.set_visible(false);
    identity.append(&progress);
    hero.append(&identity);
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    actions.set_valign(gtk::Align::Center);
    let primary = gtk::Button::with_label("Install");
    primary.add_css_class("pill-button");
    actions.append(&primary);
    hero.append(&actions);
    app_box.append(&hero);
    app_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let description = gtk::Label::new(None);
    description.set_xalign(0.0);
    description.set_wrap(true);
    description.set_selectable(true);
    app_box.append(&description);
    let tiles = grid(4);
    tiles.set_margin_top(6);
    app_box.append(&tiles);
    let links = gtk::FlowBox::new();
    links.set_selection_mode(gtk::SelectionMode::None);
    links.set_homogeneous(false);
    links.set_halign(gtk::Align::Start);
    links.set_max_children_per_line(9);
    app_box.append(&links);
    let page = AppPage {
        icon,
        name,
        subtitle,
        chip,
        primary,
        note,
        progress,
        description,
        tiles,
        links,
    };
    (app_box, back, page)
}

/// A virtualized grid of cards over the results; activating one opens its
/// app's page. Cards are only built and filled for rows on screen, so
/// icons are only fetched for those.
fn card_grid(inner: &Rc<Inner>, model: &gio::ListStore, from: &'static str) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&AppCard::new().root));
        }
    });
    let weak = Rc::downgrade(inner);
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let (Some(inner), Some(entry), Some(card)) = (
            weak.upgrade(),
            item.item().as_ref().and_then(grid_item),
            item.child()
                .and_downcast::<gtk::Box>()
                .as_ref()
                .and_then(AppCard::find),
        ) else {
            return;
        };
        fill_card(&inner, &card, &entry.app, entry.installed);
    });
    let view = gtk::GridView::new(
        Some(gtk::NoSelection::new(Some(model.clone()))),
        Some(factory),
    );
    view.set_min_columns(1);
    view.set_max_columns(3);
    view.set_single_click_activate(true);
    view.add_css_class("store-grid");
    let weak = Rc::downgrade(inner);
    view.connect_activate(move |view, position| {
        let (Some(inner), Some(item)) = (
            weak.upgrade(),
            view.model()
                .and_then(|m| m.item(position))
                .as_ref()
                .and_then(grid_item),
        ) else {
            return;
        };
        show_app(&inner, &item.app, from);
    });
    view
}

/// A card as a button, for the Explore page's small sections.
fn card_button(inner: &Rc<Inner>, app: &HubApp) -> gtk::Button {
    let card = AppCard::new();
    fill_card(inner, &card, app, installed_for(inner, app).is_some());
    card.root.remove_css_class("app-card");
    let button = gtk::Button::new();
    button.set_child(Some(&card.root));
    button.add_css_class("app-card");
    button.update_property(&[gtk::accessible::Property::Label(&app.name)]);
    let weak = Rc::downgrade(inner);
    let app = app.clone();
    button.connect_clicked(move |_| {
        if let Some(inner) = weak.upgrade() {
            show_app(&inner, &app, "explore");
        }
    });
    button
}

fn category_tile(inner: &Rc<Inner>, name: &'static str, symbol: &str, accent: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(symbolic_or_fallback(symbol));
    icon.set_pixel_size(24);
    icon.add_css_class("category-icon");
    icon.add_css_class(accent);
    content.append(&icon);
    let label = gtk::Label::new(Some(name));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    content.append(&label);
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("category-tile");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    let weak = Rc::downgrade(inner);
    button.connect_clicked(move |_| {
        if let Some(inner) = weak.upgrade() {
            show_category(&inner, name);
        }
    });
    button
}

/// The Explore page's sections, in order: Flathub's, then "Other" for apps
/// that fit none. (name, symbolic icon, accent class)
fn explore_sections() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    SECTIONS
        .iter()
        .map(|(name, _, symbol, accent)| (*name, *symbol, *accent))
        .chain(std::iter::once((
            OTHER_SECTION,
            "view-more-symbolic",
            "accent-slate",
        )))
}

fn app_count(count: usize) -> String {
    if count == 1 {
        "1 app".to_string()
    } else {
        format!("{count} apps")
    }
}

fn fill_card(inner: &Rc<Inner>, card: &AppCard, app: &HubApp, installed: bool) {
    card.name.set_text(&app.name);
    card.developer.set_text(&card_subtitle(app));
    card.summary.set_text(&app.description);
    card.chip.set_visible(installed);
    card.root.set_tooltip_text(
        app.github
            .as_ref()
            .map(|(owner, repo)| format!("{owner}/{repo}"))
            .as_deref(),
    );
    show_icon(inner, app, &card.icon);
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
        entry.set_placeholder_text(Some("Search AppImageHub…"));
        entry.add_css_class("discover-search");
        entry.set_hexpand(true);
        widget.append(&entry);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.set_vexpand(true);
        stack.add_css_class("discover");
        widget.append(&stack);

        let results_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        results_page.add_css_class("discover-clamp");
        let results_title = heading("");
        results_page.append(&results_title);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.add_css_class("dim-label");
        // Above the pages, so loading and refresh failures show on Explore too.
        widget.insert_child_after(&status, Some(&entry));

        let explore_box = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let installed_title = heading("Installed");
        explore_box.append(&installed_title);
        let installed = grid(3);
        explore_box.append(&installed);
        let spotlight_title = heading("Spotlight");
        spotlight_title.set_margin_top(10);
        explore_box.append(&spotlight_title);
        let spotlight_grid = grid(3);
        explore_box.append(&spotlight_grid);
        let categories_title = heading("Categories");
        categories_title.set_margin_top(10);
        explore_box.append(&categories_title);
        let categories = grid(3);
        categories.add_css_class("category-grid");
        explore_box.append(&categories);
        stack.add_named(&clamped_page(&explore_box), Some("explore"));
        let explore = Explore {
            installed_title,
            installed,
            spotlight_title,
            spotlight: spotlight_grid,
            categories,
        };

        let category_page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        category_page.add_css_class("discover-clamp");
        let category_back = back_button("Explore");
        category_page.append(&category_back);
        let category_title = gtk::Label::new(None);
        category_title.set_xalign(0.0);
        category_title.add_css_class("title-1");
        category_page.append(&category_title);
        let category_count = gtk::Label::new(None);
        category_count.set_xalign(0.0);
        category_count.add_css_class("dim-label");
        category_page.append(&category_count);

        let (app_box, back, page) = build_app_page();
        stack.add_named(&clamped_page(&app_box), Some("app"));

        let inner = Rc::new(Inner {
            widget,
            entry,
            reported: RefCell::default(),
            stack,
            explore,
            category: Cell::new(OTHER_SECTION),
            category_title,
            category_count,
            category_apps: gio::ListStore::new::<glib::BoxedAnyObject>(),
            app_return: Cell::new("explore"),
            results_title,
            status,
            results: gio::ListStore::new::<glib::BoxedAnyObject>(),
            page,
            current: RefCell::default(),
            apps: RefCell::default(),
            integrated: RefCell::default(),
            attempted: Cell::new(false),
            loading: Cell::new(false),
            refresh_error: RefCell::default(),
            fresh_until: Cell::new(None),
            jobs: RefCell::default(),
            follow_generation: Cell::new(0),
            icons: RefCell::new(IconQueue::new(ICON_FETCHES)),
            textures: RefCell::default(),
            failed_icons: RefCell::default(),
            on_installed: Box::new(on_installed),
            on_open: Box::new(on_open),
        });
        // The grids need `inner` for binding and activation.
        let results_grid = card_grid(&inner, &inner.results, "results");
        results_page.append(&scrolled(&results_grid));
        inner.stack.add_named(&results_page, Some("results"));
        let category_grid = card_grid(&inner, &inner.category_apps, "category");
        category_page.append(&scrolled(&category_grid));
        inner.stack.add_named(&category_page, Some("category"));
        {
            let weak = Rc::downgrade(&inner);
            inner.entry.connect_search_changed(move |entry| {
                if let Some(inner) = weak.upgrade() {
                    let query = entry.text().trim().to_lowercase();
                    if *inner.reported.borrow() == query {
                        return;
                    }
                    inner.reported.replace(query);
                    update_results(&inner);
                    show_list(&inner);
                }
            });
            let weak = Rc::downgrade(&inner);
            // A focused search entry keeps Esc to itself.
            inner.entry.connect_stop_search(move |_| {
                if let Some(inner) = weak.upgrade() {
                    HubView { inner }.handle_escape();
                }
            });
            for button in [&back, &category_back] {
                let weak = Rc::downgrade(&inner);
                button.connect_clicked(move |_| {
                    let Some(inner) = weak.upgrade() else { return };
                    let page = inner.stack.visible_child_name().unwrap_or_default();
                    let searching = !inner.entry.text().trim().is_empty();
                    if let StoreEscape::Back(target) =
                        store_escape_action(&page, inner.app_return.get(), searching)
                    {
                        inner.stack.set_visible_child_name(target);
                    }
                });
            }
            let weak = Rc::downgrade(&inner);
            inner.page.primary.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    primary_clicked(&inner);
                }
            });
        }
        update_results(&inner);
        show_list(&inner);
        let view = Self { inner };
        view.set_narrow(false);
        view
    }

    /// Matches the columns to the window width, as Discover does.
    pub fn set_narrow(&self, narrow: bool) {
        let inner = &self.inner;
        set_store_columns(
            narrow,
            &[&inner.explore.installed, &inner.explore.spotlight],
            &inner.explore.categories,
            &inner.page.tiles,
        );
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }

    /// Goes back a page or clears the search; false when there was nothing
    /// to do.
    pub fn handle_escape(&self) -> bool {
        let inner = &self.inner;
        let reported = inner.reported.borrow().clone();
        run_store_escape(
            &inner.stack,
            &inner.entry,
            inner.app_return.get(),
            &reported,
        )
    }

    pub fn focus_search(&self) {
        self.inner.entry.grab_focus();
    }

    /// Keeps a test that shows the view off the network.
    #[cfg(test)]
    pub(super) fn hold_catalogue(&self) {
        self.inner.loading.set(true);
    }

    #[cfg(test)]
    pub(super) fn open_app_for_test(&self) -> gtk::Stack {
        let app = tests::hub(None);
        set_apps(&self.inner, vec![app.clone()]);
        show_app(&self.inner, &app, "explore");
        self.inner.stack.clone()
    }

    /// Called when the view is shown: reads the cached catalogue, and
    /// fetches a newer one when the cache is stale or missing. Shown again
    /// after a load that failed, it tries again.
    pub fn activate(&self) {
        let inner = &self.inner;
        let have_apps = !inner.apps.borrow().is_empty();
        let refresh_failed = inner.refresh_error.borrow().is_some();
        let expired = inner
            .fresh_until
            .get()
            .is_none_or(|until| Instant::now() >= until);
        if !should_load(
            inner.loading.get(),
            inner.attempted.get(),
            have_apps,
            refresh_failed,
            expired,
        ) {
            return;
        }
        inner.attempted.set(true);
        inner.loading.set(true);
        inner.refresh_error.replace(None);
        update_results(inner);
        let weak = Rc::downgrade(inner);
        run_async(load_cached, move |cached| {
            let Some(inner) = weak.upgrade() else { return };
            let stale = match cached {
                Ok(Cached::Fresh(apps, left)) => {
                    set_apps(&inner, apps);
                    inner.fresh_until.set(Instant::now().checked_add(left));
                    false
                }
                Ok(Cached::Stale(apps)) => {
                    set_apps(&inner, apps);
                    true
                }
                Ok(Cached::Missing) | Err(_) => true,
            };
            if !stale {
                inner.loading.set(false);
                update_results(&inner);
                return;
            }
            update_results(&inner);
            let weak = Rc::downgrade(&inner);
            run_async(appimage_hub::fetch_feed, move |result| {
                let Some(inner) = weak.upgrade() else { return };
                inner.loading.set(false);
                match result.and_then(|r| r) {
                    Ok(apps) => {
                        set_apps(&inner, apps);
                        inner.refresh_error.replace(None);
                        inner
                            .fresh_until
                            .set(Instant::now().checked_add(appimage_hub::FEED_MAX_AGE));
                    }
                    Err(e) => {
                        inner.refresh_error.replace(Some(e));
                    }
                }
                update_results(&inner);
            });
        });
    }

    /// The apps Caerus has integrated, to mark results as installed.
    pub fn set_integrated(&self, apps: Vec<AppImageApp>) {
        reconcile_installed(&mut self.inner.jobs.borrow_mut(), &apps);
        self.inner.integrated.replace(apps);
        refresh(&self.inner);
        // Rebuilds the Explore cards too: their "Installed" chips are static.
        render_explore(&self.inner);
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

/// The results heading: what the grid below shows.
fn results_heading(have_apps: bool, shown: usize, total: usize, query: &str) -> String {
    if !have_apps {
        "AppImageHub".to_string()
    } else if query.trim().is_empty() {
        "Explore AppImageHub".to_string()
    } else if total == 0 {
        "No AppImages match this search".to_string()
    } else {
        count_text(shown, total)
    }
}

/// The note under the heading: loading, failures, and the musl caveat.
fn status_text(inner: &Inner) -> String {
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
    if cfg!(target_env = "musl") {
        lines.push("Most AppImages need glibc and may not run on this system.".to_string());
    }
    lines.join("\n")
}

/// Takes a newly loaded catalogue and rebuilds the Explore page from it.
fn set_apps(inner: &Rc<Inner>, apps: Vec<HubApp>) {
    inner.apps.replace(Rc::new(apps));
    render_explore(inner);
    let page = inner.stack.visible_child_name();
    // Also behind an app page opened from it, for Back to return to.
    if page.as_deref() == Some("category")
        || (page.as_deref() == Some("app") && inner.app_return.get() == "category")
    {
        fill_category(inner, inner.category.get());
    }
    show_list(inner);
}

/// Shows Explore while the search is empty and the catalogue has loaded,
/// else the results page (which also carries the loading and error notes).
/// Leaves a category or app page that is open alone, unless a search has
/// been typed.
fn show_list(inner: &Rc<Inner>) {
    let searching = !inner.entry.text().trim().is_empty();
    let current = inner.stack.visible_child_name();
    let on_list = matches!(current.as_deref(), None | Some("explore" | "results"));
    if !searching && !on_list {
        return;
    }
    let have_apps = !inner.apps.borrow().is_empty();
    let page = if !searching && have_apps {
        "explore"
    } else {
        "results"
    };
    inner.stack.set_visible_child_name(page);
}

/// Fills the Explore page's sections from the catalogue.
fn render_explore(inner: &Rc<Inner>) {
    render_installed(inner);
    let apps = inner.apps.borrow().clone();
    let explore = &inner.explore;
    clear_flow(&explore.spotlight);
    let picks = spotlight(&apps, today(), SPOTLIGHT);
    for app in &picks {
        explore.spotlight.insert(&card_button(inner, app), -1);
    }
    explore.spotlight_title.set_visible(!picks.is_empty());
    clear_flow(&explore.categories);
    for (name, symbol, accent) in explore_sections() {
        let count = apps.iter().filter(|app| hub_section(app) == name).count();
        if count > 0 {
            let tile = category_tile(inner, name, symbol, accent);
            tile.set_tooltip_text(Some(&app_count(count)));
            explore.categories.insert(&tile, -1);
        }
    }
}

/// Fills the Explore page's "Installed" section: catalogue apps Caerus has
/// integrated.
fn render_installed(inner: &Rc<Inner>) {
    let apps = inner.apps.borrow().clone();
    let explore = &inner.explore;
    clear_flow(&explore.installed);
    let mut installed: Vec<_> = apps
        .iter()
        .filter(|app| installed_for(inner, app).is_some())
        .collect();
    installed.sort_by_cached_key(|app| app.name.to_lowercase());
    for app in &installed {
        explore.installed.insert(&card_button(inner, app), -1);
    }
    explore.installed_title.set_visible(!installed.is_empty());
    explore.installed.set_visible(!installed.is_empty());
}

fn show_category(inner: &Rc<Inner>, name: &'static str) {
    fill_category(inner, name);
    inner.stack.set_visible_child_name("category");
}

fn fill_category(inner: &Rc<Inner>, name: &'static str) {
    inner.category.set(name);
    let apps = inner.apps.borrow().clone();
    let items: Vec<glib::BoxedAnyObject> = in_section(&apps, name)
        .into_iter()
        .map(|app| grid_object(inner, app))
        .collect();
    inner.category_title.set_text(name);
    inner.category_count.set_text(&app_count(items.len()));
    inner
        .category_apps
        .splice(0, inner.category_apps.n_items(), &items);
}

/// Searches the catalogue again and refills the grid.
fn update_results(inner: &Rc<Inner>) {
    let apps = inner.apps.borrow().clone();
    let query = inner.entry.text();
    let (found, total) = search(&apps, &query, RESULT_LIMIT);
    inner.results_title.set_text(&results_heading(
        !apps.is_empty(),
        found.len(),
        total,
        &query,
    ));
    let status = status_text(inner);
    inner.status.set_text(&status);
    inner.status.set_visible(!status.is_empty());
    let items: Vec<glib::BoxedAnyObject> = found
        .into_iter()
        .map(|app| grid_object(inner, app))
        .collect();
    inner.results.splice(0, inner.results.n_items(), &items);
}

/// Brings the cards and the app page up to date with install state.
fn refresh(inner: &Rc<Inner>) {
    for model in [&inner.results, &inner.category_apps] {
        update_chips(model, |app| installed_for(inner, app).is_some());
    }
    if inner.current.borrow().is_some() {
        fill_app(inner);
    }
}

/// The integrated app a result stands for: one updating from its
/// repository, or one installed from it in this session.
fn installed_for(inner: &Inner, app: &HubApp) -> Option<AppImageApp> {
    // Finding the repository's products scans the whole catalogue, and this
    // is asked for every card: only do it when something from the repository
    // is integrated at all. With no products named, any of its installs match.
    if installed_app(app, &[], &inner.integrated.borrow()).is_some() {
        let products = products(inner, app);
        let products: Vec<&str> = products.iter().map(String::as_str).collect();
        if let Some(found) = installed_app(app, &products, &inner.integrated.borrow()) {
            return Some(found.clone());
        }
    }
    let key = repo_key(app)?;
    installed_job(&inner.jobs.borrow(), &key).cloned()
}

/// Shows `app`'s icon in `image`: at once when loaded before, otherwise
/// once the icon queue gets to it. Cards are recycled for other apps, so
/// the image is tagged with the icon it waits for (its widget name), and a
/// late icon only lands on an image still waiting for it.
fn show_icon(inner: &Rc<Inner>, app: &HubApp, image: &gtk::Image) {
    image.set_icon_name(Some(FALLBACK_ICON));
    let key = app.icon.clone().unwrap_or_default();
    image.set_widget_name(&key);
    if key.is_empty() {
        return;
    }
    if let Some(texture) = inner.textures.borrow().get(&key) {
        image.set_paintable(Some(texture));
        return;
    }
    if inner.failed_icons.borrow().contains(&key) {
        return;
    }
    inner.icons.borrow_mut().request(key, image.downgrade());
    pump_icons(inner);
}

/// Whether `image` still waits for the icon `key`.
fn waits_for(image: &gtk::Image, key: &str) -> bool {
    image.widget_name() == key
}

/// Starts icon downloads while the queue has free slots.
fn pump_icons(inner: &Rc<Inner>) {
    loop {
        let next = inner
            .icons
            .borrow_mut()
            .next_with(|key, image| image.upgrade().is_some_and(|image| waits_for(&image, key)));
        let Some(key) = next else { return };
        let weak = Rc::downgrade(inner);
        let icon = key.clone();
        run_async(
            move || {
                let app = HubApp {
                    name: String::new(),
                    description: String::new(),
                    categories: Vec::new(),
                    author: None,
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
                            if waits_for(&image, &key) {
                                image.set_paintable(Some(&texture));
                            }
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

fn show_app(inner: &Rc<Inner>, app: &HubApp, from: &'static str) {
    inner.current.replace(Some(app.clone()));
    inner.app_return.set(from);
    fill_app(inner);
    inner.stack.set_visible_child_name("app");
    if let Some(scroller) = inner
        .stack
        .child_by_name("app")
        .and_downcast::<gtk::ScrolledWindow>()
    {
        scroller.vadjustment().set_value(0.0);
    }
}

fn page_parts(inner: &Inner) -> RowParts {
    RowParts::new(&inner.page.primary, &inner.page.note, &inner.page.progress)
}

/// Fills the app page for the current app, including its install state.
fn fill_app(inner: &Rc<Inner>) {
    let Some(app) = inner.current.borrow().clone() else {
        return;
    };
    let page = &inner.page;
    show_icon(inner, &app, &page.icon);
    page.name.set_text(&app.name);
    page.subtitle.set_text(&card_subtitle(&app));
    let installed = installed_for(inner, &app).is_some();
    page.chip
        .set_text(if installed { "Installed" } else { "Available" });
    for class in ["chip-ok", "chip-accent"] {
        page.chip.remove_css_class(class);
    }
    page.chip
        .add_css_class(if installed { "chip-ok" } else { "chip-accent" });
    let action = row_action(&app, installed);
    page.primary.set_visible(action != RowAction::LinkOnly);
    page.primary.set_sensitive(true);
    page.primary.remove_css_class("suggested-action");
    page.primary.set_label(if action == RowAction::Open {
        "Open"
    } else {
        "Install"
    });
    if action == RowAction::Install {
        page.primary.add_css_class("suggested-action");
    }
    page.note.set_visible(false);
    page.progress.set_visible(false);
    if action == RowAction::Install {
        show_job(inner, &app, &page_parts(inner));
    }
    page.description.set_text(&app.description);
    page.description.set_visible(!app.description.is_empty());

    clear_flow(&page.tiles);
    for (icon, value, caption) in detail_tiles(&app) {
        page.tiles.insert(&tile(icon, &value, caption), -1);
    }
    clear_flow(&page.links);
    let mut links = Vec::new();
    if let Some(url) = &app.project_url {
        links.push((url.clone(), "Website"));
    }
    if let Some((owner, repo)) = &app.github {
        links.push((format!("https://github.com/{owner}/{repo}"), "GitHub"));
    }
    for (url, label) in &links {
        page.links.insert(&link_or_text(url, label), -1);
    }
    page.links.set_visible(!links.is_empty());
}

fn primary_clicked(inner: &Rc<Inner>) {
    let Some(app) = inner.current.borrow().clone() else {
        return;
    };
    match row_action(&app, installed_for(inner, &app).is_some()) {
        RowAction::Open => {
            if let Some(installed) = installed_for(inner, &app) {
                (inner.on_open)(&installed);
            }
        }
        RowAction::Install => start_install(inner, &app, &page_parts(inner)),
        RowAction::LinkOnly => {}
    }
}

/// The app page's install widgets, held weakly so a running install never
/// keeps the view alive.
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

/// Shows `app`'s install job, if any, on the app page, and keeps a running
/// one's progress current.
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

/// Polls `progress` into the app page while the page shows this install's
/// app and the install runs.
fn follow(inner: &Rc<Inner>, key: &str, parts: &RowParts, progress: Progress) {
    let shown = |inner: &Inner| {
        inner
            .current
            .borrow()
            .as_ref()
            .and_then(repo_key)
            .as_deref()
            == Some(key)
    };
    if !shown(inner) {
        return;
    }
    parts.show_progress(progress.lock().ok().and_then(|p| *p));
    let generation = inner.follow_generation.get() + 1;
    inner.follow_generation.set(generation);
    let weak = Rc::downgrade(inner);
    let key = key.to_owned();
    let parts = parts.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
        let Some(inner) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let running = matches!(
            inner.jobs.borrow().get(&key),
            Some(Job::Running(running)) if Arc::ptr_eq(running, &progress)
        );
        let shown = inner
            .current
            .borrow()
            .as_ref()
            .and_then(repo_key)
            .as_deref()
            == Some(key.as_str());
        if !running || !shown || parts.is_gone() || inner.follow_generation.get() != generation {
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
    refresh(&inner);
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
    let products = products(inner, app);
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
            let products: Vec<&str> = products.iter().map(String::as_str).collect();
            let candidates: Vec<ReleaseAsset> =
                product_assets(&candidate_assets(&assets, arch), &app.name, &products)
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
                        return finish(&job.weak, &job.key, Err(NO_WINDOW.to_string()));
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
            return finish(&self.weak, &self.key, Err(NO_WINDOW.to_string()));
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
        run_async_unfinished(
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
                    return finish(&weak, &key, Err(NO_WINDOW.to_string()));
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
                    run_async_unfinished(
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

    pub(super) fn hub(github: Option<(&str, &str)>) -> HubApp {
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
        // (loading, attempted, have apps, last refresh failed, expired)
        assert!(should_load(false, false, false, false, false));
        assert!(!should_load(true, false, false, false, false));
        assert!(!should_load(true, true, false, true, false));
        assert!(!should_load(false, true, true, false, false));
        assert!(should_load(false, true, false, true, false));
        assert!(should_load(false, true, true, true, false));
        assert!(should_load(false, true, false, false, false));
    }

    #[test]
    fn an_expired_catalogue_is_checked_again_unless_a_load_runs() {
        assert!(should_load(false, true, true, false, true));
        assert!(!should_load(true, true, true, false, true));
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

    #[test]
    fn cards_name_the_author_or_the_categories_or_the_repository() {
        let mut app = hub(Some(("me", "app")));
        assert_eq!(card_subtitle(&app), "me/app");
        app.categories = vec!["Graphics".into(), "Utility".into()];
        assert_eq!(card_subtitle(&app), "Graphics, Utility");
        app.author = Some("Ada".into());
        assert_eq!(card_subtitle(&app), "Ada");
        assert_eq!(card_subtitle(&hub(None)), "AppImageHub");
    }

    #[test]
    fn the_app_page_tiles_show_source_license_and_category() {
        let mut app = hub(Some(("me", "app")));
        assert_eq!(
            detail_tiles(&app),
            vec![(
                "network-server-symbolic",
                "GitHub · me/app".to_string(),
                "Source"
            )]
        );
        app.license = Some("MIT".into());
        app.categories = vec!["Graphics".into(), "Utility".into()];
        assert_eq!(
            detail_tiles(&app),
            vec![
                (
                    "network-server-symbolic",
                    "GitHub · me/app".to_string(),
                    "Source"
                ),
                ("text-x-generic-symbolic", "MIT".to_string(), "License"),
                (
                    "image-x-generic-symbolic",
                    "Graphics".to_string(),
                    "Category"
                ),
            ]
        );
        assert_eq!(
            detail_tiles(&hub(None))[0],
            (
                "network-server-symbolic",
                "AppImageHub".to_string(),
                "Source"
            )
        );
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn results_are_cards_that_open_an_app_page_and_the_view_is_freed() {
        crate::ui::run_on_gtk_thread(|| {
            let view = HubView::new(|| {}, |_| {});
            view.inner
                .apps
                .replace(Rc::new(vec![hub(Some(("me", "app")))]));
            view.inner.entry.set_text("app");
            update_results(&view.inner);
            assert_eq!(view.inner.results.n_items(), 1);
            assert_eq!(view.inner.results_title.text(), "1 result");
            let app = view.inner.apps.borrow()[0].clone();
            show_app(&view.inner, &app, "results");
            assert_eq!(
                view.inner.stack.visible_child_name().as_deref(),
                Some("app")
            );
            assert_eq!(view.inner.page.name.text(), "App");
            assert_eq!(view.inner.page.primary.label().as_deref(), Some("Install"));
            assert_eq!(view.inner.page.chip.text(), "Available");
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
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_empty_search_explores_and_pages_return_where_they_came_from() {
        crate::ui::run_on_gtk_thread(|| {
            let view = HubView::new(|| {}, |_| {});
            let page = |view: &HubView| view.inner.stack.visible_child_name();
            assert_eq!(page(&view).as_deref(), Some("results"));
            let mut game = hub(Some(("me", "game")));
            game.name = "Game".into();
            game.categories = vec!["Game".into()];
            let mut odd = hub(None);
            odd.name = "Odd".into();
            odd.categories = Vec::new();
            set_apps(&view.inner, vec![game.clone(), odd]);
            assert_eq!(page(&view).as_deref(), Some("explore"));
            let tiles = std::iter::successors(
                view.inner.explore.categories.first_child(),
                gtk::Widget::next_sibling,
            )
            .count();
            assert_eq!(tiles, 2, "Games and Other");

            show_category(&view.inner, "Games");
            assert_eq!(view.inner.category_apps.n_items(), 1);
            assert_eq!(view.inner.category_count.text(), "1 app");
            show_app(&view.inner, &game, "category");
            view.inner
                .stack
                .set_visible_child_name(view.inner.app_return.get());
            assert_eq!(page(&view).as_deref(), Some("category"));

            // A reload leaves the open page alone, and Back from an app page
            // shows the new catalogue; typing searches.
            show_app(&view.inner, &game, "category");
            let mut chess = game.clone();
            chess.name = "Chess".into();
            set_apps(&view.inner, vec![game.clone(), chess]);
            assert_eq!(page(&view).as_deref(), Some("app"));
            assert!(view.handle_escape());
            assert_eq!(page(&view).as_deref(), Some("category"));
            assert_eq!(view.inner.category_apps.n_items(), 2);
            assert_eq!(view.inner.category_count.text(), "2 apps");
            set_apps(&view.inner, vec![game]);
            assert_eq!(page(&view).as_deref(), Some("category"));
            assert_eq!(view.inner.category_apps.n_items(), 1);
            view.inner.entry.set_text("game");
            update_results(&view.inner);
            show_list(&view.inner);
            assert_eq!(page(&view).as_deref(), Some("results"));
            view.inner.entry.set_text("");
            show_list(&view.inner);
            assert_eq!(page(&view).as_deref(), Some("explore"));
        });
    }

    /// Runs the main loop until `done`, or for `limit` at most.
    fn pump_until(limit: std::time::Duration, done: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + limit;
        while !done() && Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_keeps_the_search_when_leaving_an_app_page() {
        crate::ui::run_on_gtk_thread(|| {
            let second = std::time::Duration::from_secs(1);
            let view = HubView::new(|| {}, |_| {});
            let page = || view.inner.stack.visible_child_name().unwrap_or_default();
            // No catalogue yet: nothing to clear or go back from.
            assert!(!view.handle_escape());
            let mut game = hub(Some(("me", "game")));
            game.name = "Game".into();
            game.categories = vec!["Game".into()];
            set_apps(&view.inner, vec![game.clone()]);
            view.inner.entry.set_text("game");
            pump_until(second / 2, || false);
            assert_eq!(page(), "results");
            show_app(&view.inner, &game, "results");

            // The key, as the focused entry reports it.
            view.inner.entry.emit_by_name::<()>("stop-search", &[]);
            assert_eq!(page(), "results");
            assert_eq!(view.inner.entry.text(), "game");
            assert!(view.handle_escape());
            assert_eq!(page(), "explore");
            assert_eq!(view.inner.entry.text(), "");
            assert!(!view.handle_escape());

            // Right after typing, before the delayed search arrives.
            show_app(&view.inner, &game, "explore");
            view.inner.entry.set_text("game");
            assert!(view.handle_escape());
            assert_eq!(view.inner.entry.text(), "");
            pump_until(second / 2, || false);
            assert_eq!(page(), "app", "a late search moved the page");

            // An edited search is undone, and the app page stays.
            view.inner.entry.set_text("game");
            pump_until(second / 2, || false);
            show_app(&view.inner, &game, "results");
            view.inner.entry.insert_text("r", &mut 4);
            assert_eq!(view.inner.entry.text(), "gamer");
            assert!(view.handle_escape());
            pump_until(second / 2, || false);
            assert_eq!(page(), "app");
            assert_eq!(view.inner.entry.text(), "game");
        });
    }

    /// The cards on screen under `root`, as (name, chip shown), by name.
    fn cards_on_screen(root: &gtk::Widget) -> Vec<(String, bool)> {
        let mut cards = Vec::new();
        let mut pending = vec![root.clone()];
        while let Some(widget) = pending.pop() {
            if !widget.is_mapped() {
                continue;
            }
            if let Some(card) = widget.downcast_ref::<gtk::Box>().and_then(AppCard::find) {
                cards.push((card.name.text().to_string(), card.chip.is_visible()));
                continue;
            }
            pending.extend(std::iter::successors(
                widget.first_child(),
                gtk::Widget::next_sibling,
            ));
        }
        cards.sort();
        cards
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn installing_an_app_updates_its_card() {
        crate::ui::run_on_gtk_thread(|| {
            let second = std::time::Duration::from_secs(1);
            let view = HubView::new(|| {}, |_| {});
            let apps = ["One", "Two"].map(|name| {
                let mut app = hub(Some(("me", name)));
                app.name = name.into();
                app.description = "A tool".into();
                app.categories = vec!["Game".into()];
                app
            });
            set_apps(&view.inner, apps.to_vec());
            let window = gtk::Window::new();
            window.set_default_size(1100, 820);
            window.set_child(Some(view.widget()));
            window.present();
            view.inner.entry.set_text("tool");
            // The entry reports the search after a delay, which refills the
            // grid; let that happen before installing anything.
            pump_until(second / 2, || false);

            let shows = |expected: [bool; 2]| {
                let expected = vec![
                    ("One".to_string(), expected[0]),
                    ("Two".to_string(), expected[1]),
                ];
                pump_until(second, || cards_on_screen(view.widget()) == expected);
                assert_eq!(cards_on_screen(view.widget()), expected);
            };
            let one = AppImageApp {
                desktop_path: "/nonexistent/one.desktop".into(),
                update_source: "github:me/One:One-*.AppImage".into(),
                ..Default::default()
            };
            shows([false, false]);
            let untouched = view.inner.results.item(1);
            view.set_integrated(vec![one.clone()]);
            shows([true, false]);
            assert_eq!(
                view.inner.results.item(1),
                untouched,
                "a card whose state did not change was replaced"
            );
            view.set_integrated(Vec::new());
            shows([false, false]);

            // The category grid is a second model, filled before the change.
            view.inner.entry.set_text("");
            pump_until(second / 2, || false);
            show_category(&view.inner, "Games");
            shows([false, false]);
            view.set_integrated(vec![one]);
            shows([true, false]);
            let grid = view
                .inner
                .stack
                .visible_child()
                .and_then(|page| page.last_child())
                .and_downcast::<gtk::ScrolledWindow>()
                .and_then(|scroller| scroller.child())
                .and_downcast::<gtk::GridView>()
                .expect("the category page ends with its grid");
            grid.emit_by_name::<()>("activate", &[&0u32]);
            assert_eq!(view.inner.page.name.text(), "One");
            assert_eq!(view.inner.page.primary.label().as_deref(), Some("Open"));
            window.destroy();
        });
    }

    /// Writes PNGs of the Find view to `CAERUS_SCREENSHOT_DIR` from the
    /// saved AppImageHub catalogue, for a visual check.
    #[test]
    #[ignore = "requires a GTK display and a saved AppImageHub catalogue; run with --ignored"]
    fn screenshot_hub() {
        let Some(dir) = std::env::var_os("CAERUS_SCREENSHOT_DIR") else {
            return;
        };
        let (Cached::Fresh(apps, _) | Cached::Stale(apps)) = load_cached() else {
            return;
        };
        crate::ui::run_on_gtk_thread(move || {
            let view = HubView::new(|| {}, |_| {});
            view.inner.attempted.set(true);
            set_apps(&view.inner, apps);
            let window = gtk::Window::new();
            let css = gtk::CssProvider::new();
            css.load_from_string(include_str!("style.css"));
            gtk::style_context_add_provider_for_display(
                &WidgetExt::display(&window),
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            window.set_default_size(1100, 820);
            window.set_child(Some(view.widget()));
            window.present();
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let shoot = |name: &str| {
                let context = glib::MainContext::default();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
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
                window
                    .renderer()
                    .unwrap()
                    .render_texture(snapshot.to_node().unwrap(), None)
                    .save_to_png(dir.join(format!("appimagehub-{name}.png")))
                    .unwrap();
            };
            shoot("explore");
            show_category(&view.inner, "Games");
            shoot("category");
            view.inner.entry.set_text("image");
            update_results(&view.inner);
            shoot("search");
            let first = grid_item(&view.inner.results.item(0).unwrap()).unwrap();
            show_app(&view.inner, &first.app, "results");
            shoot("app");
            window.destroy();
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
