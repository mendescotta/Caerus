//! Store-style discovery: categories, recommendations, search and an
//! application page, over what every source offers.
use super::catalog::{category_icon, CATEGORIES, FEATURED};
use super::discover_appimage::{show_icon, AppImageSource};
use super::discover_flatpak::FlatpakSource;
use super::discover_items::{
    default_offer, installed, merge, search, Entry, Icon, OfferKey, Source,
};
use super::discover_system::{set_package_icon, OpenPackage, SystemSource};
use super::store_parts::{
    card_button, card_grid, category_tile, clamped, clear_flow, clear_icon_tile, grid, heading,
    set_icon_tile, set_store_columns, AppCard, StorePages, CARD_ICON,
};
use crate::backend::package::Package;
use crate::backend::package_store::PackageStore;
use crate::ui::widgets::{EmptyState, PageHeader};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Front-page recommendations are capped so the page stays a quick overview.
const MAX_RECOMMENDED: usize = 12;
/// The app on the app page: how it can be had, and the way chosen there.
struct Shown {
    offers: Vec<OfferKey>,
    chosen: OfferKey,
}

/// A titled group of cards on Explore, hidden while empty.
struct Section {
    title: gtk::Label,
    cards: gtk::FlowBox,
    /// The app behind each card.
    apps: RefCell<Vec<OfferKey>>,
}

impl Section {
    fn new(page: &gtk::Box, title: &str) -> Self {
        let title = heading(title);
        title.set_margin_top(10);
        page.append(&title);
        let cards = grid(3);
        page.append(&cards);
        Self {
            title,
            cards,
            apps: RefCell::default(),
        }
    }

    fn fill(&self, inner: &Rc<Inner>, entries: &[&Entry]) {
        clear_flow(&self.cards);
        self.apps.borrow_mut().clear();
        for &entry in entries {
            let Some(app) = first_key(entry).cloned() else {
                continue;
            };
            self.apps.borrow_mut().push(app.clone());
            let weak = Rc::downgrade(inner);
            let card = card_button(
                &entry.name,
                |card| fill_card(card, entry),
                move || {
                    if let Some(inner) = weak.upgrade() {
                        show_app(&inner, &app, "explore");
                    }
                },
            );
            self.cards.insert(&card, -1);
        }
        self.title.set_visible(!entries.is_empty());
        self.cards.set_visible(!entries.is_empty());
    }
}

struct Inner {
    root: gtk::Box,
    header: PageHeader,
    search: gtk::SearchEntry,
    pages: Rc<StorePages>,
    categories: gtk::FlowBox,
    installed: Section,
    recommended: Section,
    recent: Section,
    empty: gtk::Label,
    no_results: EmptyState,
    results: gio::ListStore,
    results_cards: Rc<ShownCards>,
    results_grid: gtk::GridView,
    category: gio::ListStore,
    category_cards: Rc<ShownCards>,
    category_grid: gtk::GridView,
    system: Rc<SystemSource>,
    flatpak: RefCell<Option<Rc<FlatpakSource>>>,
    appimage: RefCell<Option<Rc<AppImageSource>>>,
    /// Above every page: title, search, and what is loading or failed.
    head: gtk::Box,
    /// What a source lets one set up, at the end of Explore.
    tools: gtk::Box,
    entries: RefCell<Vec<Entry>>,
    /// The search as last reported by the entry, trimmed and in lower case.
    query: RefCell<String>,
    /// Empty until a category is opened.
    current_category: RefCell<String>,
    /// What the application page shows, while that page is open.
    current_app: RefCell<Option<Shown>>,
    /// Explore is out of date.
    dirty: Cell<bool>,
    narrow: Cell<bool>,
}

#[derive(Clone)]
pub struct Discover {
    inner: Rc<Inner>,
}

impl Discover {
    pub fn new(open: OpenPackage) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("discover-headed");

        // Above the pages, so a search can start from any of them.
        let head = gtk::Box::new(gtk::Orientation::Vertical, 14);
        head.add_css_class("discover-head");
        let header = PageHeader::new("Discover", "Applications from every source");
        head.append(header.widget());
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search applications…"));
        search.update_property(&[gtk::accessible::Property::Label("Search applications")]);
        head.append(&search);
        root.append(&clamped(&head));

        let explore = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let installed = Section::new(&explore, "Installed");
        explore.append(&heading("Categories"));
        let categories = grid(3);
        explore.append(&categories);
        let recommended = Section::new(&explore, "Recommended");
        let recent = Section::new(&explore, "New & Updated");
        let empty = gtk::Label::new(Some("Loading the local application catalog…"));
        empty.set_wrap(true);
        empty.add_css_class("dim-label");
        empty.set_margin_top(24);
        explore.append(&empty);
        let tools = gtk::Box::new(gtk::Orientation::Vertical, 6);
        tools.set_margin_top(10);
        explore.append(&tools);

        let no_results = EmptyState::new(
            "edit-find-symbolic",
            "No applications match this search",
            "Try another name, or search all packages from the header.",
        );

        let inner = Rc::new_cyclic(|weak| {
            let results = gio::ListStore::new::<glib::BoxedAnyObject>();
            let results_cards = Rc::<ShownCards>::default();
            let results_grid = entry_grid(weak, &results, &results_cards, "results");
            let category = gio::ListStore::new::<glib::BoxedAnyObject>();
            let category_cards = Rc::<ShownCards>::default();
            let category_grid = entry_grid(weak, &category, &category_cards, "category");
            let pages = StorePages::new(&explore, &results_grid, &category_grid);
            root.append(&pages.stack);
            if let Some(page) = pages.results_title.parent() {
                no_results
                    .widget()
                    .insert_after(&page, Some(&pages.results_title));
            }
            Inner {
                root,
                header,
                search,
                pages,
                categories,
                installed,
                recommended,
                recent,
                empty,
                no_results,
                results,
                results_cards,
                results_grid,
                category,
                category_cards,
                category_grid,
                system: SystemSource::new(open),
                flatpak: RefCell::default(),
                appimage: RefCell::default(),
                head,
                tools,
                entries: RefCell::default(),
                query: RefCell::default(),
                current_category: RefCell::default(),
                current_app: RefCell::default(),
                dirty: Cell::new(false),
                narrow: Cell::new(false),
            }
        });
        set_columns(&inner);

        let weak = Rc::downgrade(&inner);
        inner.root.connect_map(move |_| {
            if let Some(inner) = weak.upgrade() {
                render_if_visible(&inner);
                let appimage = inner.appimage.borrow().clone();
                if let Some(source) = appimage {
                    source.activate();
                }
            }
        });
        let weak = Rc::downgrade(&inner);
        inner
            .pages
            .stack
            .connect_visible_child_name_notify(move |stack| {
                if let Some(inner) = weak.upgrade() {
                    let page = stack.visible_child_name().unwrap_or_default();
                    let titled = matches!(page.as_str(), "explore" | "results");
                    inner.header.widget().set_visible(titled);
                    if page != "app" {
                        let left = inner.current_app.take();
                        if let Some(shown) = left.filter(|_| page == "explore") {
                            focus_card(&inner, &shown);
                        }
                    }
                }
            });
        let weak = Rc::downgrade(&inner);
        inner.search.connect_search_changed(move |entry| {
            if let Some(inner) = weak.upgrade() {
                set_query(&inner, &entry.text());
            }
        });
        // A focused search entry keeps Esc to itself.
        let weak = Rc::downgrade(&inner);
        inner.search.connect_stop_search(move |_| {
            if let Some(inner) = weak.upgrade() {
                Discover { inner }.handle_escape();
            }
        });
        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub fn set_flatpak(&self, source: Rc<FlatpakSource>) {
        let inner = &self.inner;
        inner.head.append(source.status());
        inner.tools.append(source.tools());
        let weak = Rc::downgrade(inner);
        source.connect_changed(move || {
            if let Some(inner) = weak.upgrade() {
                refresh(&inner);
            }
        });
        inner.flatpak.replace(Some(source));
        refresh(inner);
    }

    pub fn set_appimage(&self, source: Rc<AppImageSource>) {
        let inner = &self.inner;
        inner.head.append(source.status());
        inner.tools.append(source.tools());
        let weak = Rc::downgrade(inner);
        source.connect_changed(move || {
            if let Some(inner) = weak.upgrade() {
                refresh(&inner);
            }
        });
        inner.appimage.replace(Some(source));
        refresh(inner);
    }

    pub fn focus_search(&self) {
        self.inner.search.grab_focus();
    }

    /// Lets the application page queue changes in the shared store.
    pub fn connect_store(&self, store: PackageStore, on_marks_changed: impl Fn() + 'static) {
        self.inner.system.connect_store(store, on_marks_changed);
    }

    /// Marks can change elsewhere (package table, pending bar); keep the
    /// visible application page and badges in step.
    /// Called on every status-bar update while Discover is shown; it only
    /// touches cards and the app page when a catalog app's mark changed.
    pub fn refresh_marks(&self) {
        refresh_marks(&self.inner);
    }

    pub fn set_narrow(&self, narrow: bool) {
        if self.inner.narrow.replace(narrow) != narrow {
            set_columns(&self.inner);
        }
    }

    pub fn set_packages(&self, packages: &[Package]) {
        // Until now it says that they are loading.
        self.inner.empty.set_text(
            "No catalog applications are available in your enabled repositories. \
             Browse System Packages for the complete list.",
        );
        self.inner.system.set_packages(packages);
        refresh(&self.inner);
    }

    /// Goes back a page or clears the search; false when there was nothing
    /// to do.
    pub fn handle_escape(&self) -> bool {
        let query = self.inner.query.borrow().clone();
        self.inner.pages.escape(&self.inner.search, &query)
    }

    #[cfg(test)]
    pub fn show_for_test(&self, category: &str, package: &str) -> bool {
        if package.is_empty() {
            show_category(&self.inner, category);
            return true;
        }
        let app = OfferKey::System(package.to_string());
        let known = find(&self.inner.entries.borrow(), &app).is_some();
        if known {
            show_app(&self.inner, &app, "explore");
        }
        known
    }

    #[cfg(test)]
    pub fn available_count(&self) -> usize {
        self.inner.entries.borrow().len()
    }

    #[cfg(test)]
    pub fn smoke_test_sections_and_search(&self, packages: &[Package]) {
        let inner = &self.inner;
        let page = || inner.pages.stack.visible_child_name().unwrap_or_default();
        assert!(
            inner.recommended.cards.first_child().is_none(),
            "hidden Discover must not build app widgets at startup"
        );
        assert_eq!(inner.results.n_items() + inner.category.n_items(), 0);
        render_explore(inner);
        assert!(inner.categories.child_at_index(0).is_some());
        assert!(inner.recommended.cards.child_at_index(0).is_some());
        assert!(inner.recommended.cards.child_at_index(2).is_none());
        show_category(inner, "Web");
        assert_eq!(page(), "category");
        assert_eq!(inner.category.n_items(), 1);
        let firefox = OfferKey::System("firefox".into());
        show_app(inner, &firefox, "category");
        assert!(!inner.header.widget().is_visible());
        assert_eq!(inner.pages.app.name.text(), "Firefox");
        let primary = inner.pages.app.actions.first_child();
        assert_eq!(
            primary
                .and_downcast::<gtk::Button>()
                .and_then(|button| button.label())
                .as_deref(),
            Some("Update")
        );
        assert!(self.handle_escape());
        assert_eq!(page(), "category");
        assert!(self.handle_escape());
        assert_eq!(page(), "explore");
        assert!(inner.header.widget().is_visible());

        inner.search.set_text("no-such-application");
        set_query(inner, &inner.search.text());
        assert_eq!(page(), "results");
        assert_eq!(inner.results.n_items(), 0);
        assert!(inner.no_results.widget().is_visible());
        inner.search.set_text("firefox");
        set_query(inner, &inner.search.text());
        assert_eq!(inner.results.n_items(), 1);
        assert!(!inner.no_results.widget().is_visible());
        inner.search.emit_by_name::<()>("stop-search", &[]);
        assert_eq!(inner.search.text(), "", "Esc clears the search");
        // The emptied entry reports at once.
        assert_eq!(page(), "explore", "Esc must bring the front page back");

        show_app(inner, &firefox, "explore");
        self.set_packages(&[]);
        assert_eq!(page(), "explore");
        assert!(inner.current_app.borrow().is_none());
        self.set_packages(packages);
    }
}

/// The cards a grid has made, each with the item it last showed.
#[derive(Default)]
struct ShownCards(RefCell<Vec<(glib::WeakRef<gtk::Box>, glib::WeakRef<glib::Object>)>>);

impl ShownCards {
    fn set(&self, card: &AppCard, item: &glib::Object) {
        let mut cards = self.0.borrow_mut();
        cards.retain(|(root, _)| root.upgrade().is_some_and(|root| root != card.root));
        cards.push((card.root.downgrade(), item.downgrade()));
    }

    /// Fills the card showing `item` again, if there is one.
    fn update(&self, item: &glib::Object, entry: &Entry) {
        // The newest first: a card scrolled away may have shown it before.
        let card = self.0.borrow().iter().rev().find_map(|(root, shown)| {
            let shows_it = shown.upgrade().is_some_and(|shown| shown == *item);
            root.upgrade().filter(|_| shows_it)
        });
        if let Some(card) = card.as_ref().and_then(AppCard::find) {
            fill_card(&card, entry);
        }
    }
}

/// A grid of cards over `model`, whose app pages go back to `from`.
fn entry_grid(
    weak: &Weak<Inner>,
    model: &gio::ListStore,
    cards: &Rc<ShownCards>,
    from: &'static str,
) -> gtk::GridView {
    let weak = weak.clone();
    let cards = cards.clone();
    card_grid(
        model,
        move |card, item| {
            if let Some(entry) = entry_of(item) {
                fill_card(card, &entry);
                cards.set(card, item);
            }
        },
        move |item| {
            let app = entry_of(item).and_then(|entry| first_key(&entry).cloned());
            if let (Some(inner), Some(app)) = (weak.upgrade(), app) {
                show_app(&inner, &app, from);
            }
        },
    )
}

fn entry_of(item: &glib::Object) -> Option<Entry> {
    let item = item.downcast_ref::<glib::BoxedAnyObject>()?;
    item.try_borrow::<Entry>().ok().map(|entry| entry.clone())
}

/// Stands for the app: its first offer stays the first when others come or go.
fn first_key(entry: &Entry) -> Option<&OfferKey> {
    entry.offers.first().map(|offer| &offer.key)
}

fn find<'a>(entries: &'a [Entry], app: &OfferKey) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|entry| entry.offers.iter().any(|offer| offer.key == *app))
}

/// Sets every part of the card: grids reuse them.
fn fill_card(card: &AppCard, entry: &Entry) {
    set_entry_icon(&card.icon, CARD_ICON, entry);
    card.name.set_text(&entry.name);
    card.developer.set_text(&entry.developer);
    card.summary.set_text(&entry.summary);
    card.set_chip(default_offer(entry).and_then(|offer| offer.chip));
    let mut tags: Vec<_> = entry
        .offers
        .iter()
        .map(|o| o.key.source().label())
        .collect();
    tags.dedup();
    card.set_tags(&tags);
    // The card cuts long texts off.
    card.root
        .set_tooltip_text(Some(&format!("{} · {}", entry.developer, entry.summary)));
}

/// The app's own icon when there is one, otherwise its category's symbol.
pub(super) fn set_entry_icon(image: &gtk::Image, size: i32, entry: &Entry) {
    clear_icon_tile(image, size);
    match &entry.icon {
        Icon::Package { package, desktop } => {
            set_package_icon(image, size, package, desktop, entry.category);
        }
        Icon::File(file)
        | Icon::Flatpak {
            file: Some(file), ..
        } => image.set_from_gicon(&gio::FileIcon::new(&gio::File::for_path(file))),
        Icon::Flatpak { id, .. } if gtk::IconTheme::for_display(&image.display()).has_icon(id) => {
            image.set_icon_name(Some(id));
        }
        Icon::Hub(key) => {
            set_icon_tile(image, size, category_icon(entry.category));
            show_icon(image, size, key);
        }
        _ => set_icon_tile(image, size, category_icon(entry.category)),
    }
}

fn set_columns(inner: &Inner) {
    set_store_columns(
        inner.narrow.get(),
        &[
            &inner.installed.cards,
            &inner.recommended.cards,
            &inner.recent.cards,
        ],
        &inner.categories,
        &inner.pages.app.tiles,
    );
}

/// Brings every page up to date after a source changed.
fn refresh(inner: &Rc<Inner>) {
    let flatpaks = inner
        .flatpak
        .borrow()
        .as_ref()
        .map(|source| source.entries());
    let appimages = inner
        .appimage
        .borrow()
        .as_ref()
        .map(|source| source.entries());
    let entries = merge(
        inner.system.entries(),
        flatpaks.unwrap_or_default(),
        appimages.unwrap_or_default(),
        flatpak_id,
    );
    inner.entries.replace(entries);
    inner.dirty.set(true);
    render_if_visible(inner);
    if !inner.query.borrow().is_empty() {
        update_results(inner);
    }
    if !inner.current_category.borrow().is_empty() {
        update_category(inner);
    }
    if inner.pages.stack.visible_child_name().as_deref() == Some("app") {
        fill_app_page(inner);
    }
}

/// The Flatpak of the same program: a desktop file named like a Flatpak ID is
/// that app's own, wherever it was installed from.
fn flatpak_id(entry: &Entry) -> Option<&'static str> {
    match entry.icon {
        Icon::Package { desktop, .. } => desktop.strip_suffix(".desktop"),
        _ => None,
    }
}

fn refresh_marks(inner: &Rc<Inner>) {
    if inner.system.refresh_marks() {
        refresh(inner);
    }
}

fn render_if_visible(inner: &Rc<Inner>) {
    if inner.root.is_mapped() && inner.dirty.replace(false) {
        render_explore(inner);
    }
}

fn render_explore(inner: &Rc<Inner>) {
    clear_flow(&inner.categories);
    let entries = inner.entries.borrow();
    inner.empty.set_visible(entries.is_empty());
    for &category in CATEGORIES {
        if !entries.iter().any(|entry| entry.category == category) {
            continue;
        }
        let symbol = category_icon(category);
        let weak = Rc::downgrade(inner);
        let tile = category_tile(category, symbol, move || {
            if let Some(inner) = weak.upgrade() {
                show_category(&inner, category);
            }
        });
        inner.categories.insert(&tile, -1);
    }
    inner.installed.fill(inner, &installed(&entries));
    inner.recommended.fill(inner, &recommendations(&entries));
    let recent = inner
        .flatpak
        .borrow()
        .as_ref()
        .map(|source| source.recent());
    let recent = recent.unwrap_or_default();
    let recent: Vec<_> = recent
        .iter()
        .filter_map(|app| find(&entries, app))
        .collect();
    inner.recent.fill(inner, &recent);
}

fn recommendations(entries: &[Entry]) -> Vec<&Entry> {
    // Anyone can add an AppImage to the catalogue under a well-known name.
    let entries: Vec<_> = entries
        .iter()
        .filter(|entry| first_key(entry).is_some_and(|key| key.source() != Source::AppImage))
        .collect();
    let featured = |name: &&str| entries.iter().find(|entry| entry.name == *name);
    let mut picks: Vec<&Entry> = FEATURED.iter().filter_map(featured).copied().collect();
    // Top up from each section so a sparse repository still gets a full front page.
    for category in CATEGORIES {
        if picks.len() >= MAX_RECOMMENDED {
            break;
        }
        if let Some(entry) = entries.iter().find(|entry| {
            entry.category == *category && !picks.iter().any(|pick| pick.name == entry.name)
        }) {
            picks.push(entry);
        }
    }
    picks.truncate(MAX_RECOMMENDED);
    picks
}

/// Shows the apps matching `query`, or Explore when it is empty.
fn set_query(inner: &Rc<Inner>, query: &str) {
    let query = query.trim().to_lowercase();
    if *inner.query.borrow() == query {
        return;
    }
    let searching = !query.is_empty();
    inner.query.replace(query);
    if searching {
        update_results(inner);
        scroll_to_top(&inner.results_grid);
    }
    inner.pages.set_searching(searching);
}

fn update_results(inner: &Inner) {
    let entries = inner.entries.borrow();
    let found = search(&entries, &inner.query.borrow());
    inner
        .pages
        .results_title
        .set_text(&results_title(found.len()));
    inner.no_results.widget().set_visible(found.is_empty());
    show_entries(&inner.results, &inner.results_cards, &found);
}

fn results_title(count: usize) -> String {
    match count {
        0 => "No results".to_string(),
        1 => "1 application".to_string(),
        n => format!("{n} applications"),
    }
}

fn show_category(inner: &Rc<Inner>, category: &str) {
    inner.current_category.replace(category.to_string());
    inner.pages.category_title.set_text(category);
    update_category(inner);
    scroll_to_top(&inner.category_grid);
    inner.pages.show_category();
}

fn update_category(inner: &Inner) {
    let entries = inner.entries.borrow();
    let category = inner.current_category.borrow();
    let mut found: Vec<_> = entries
        .iter()
        .filter(|entry| entry.category == *category)
        .collect();
    found.sort_by_cached_key(|entry| entry.name.to_lowercase());
    inner.pages.category_count.set_text(&if found.len() == 1 {
        "1 application".to_string()
    } else {
        format!("{} applications", found.len())
    });
    show_entries(&inner.category, &inner.category_cards, &found);
}

/// Makes `model` hold `entries`. While they are the same apps, the items stay
/// and only changed cards are filled again: replacing the item of the focused
/// card would send the focus, and the scroll position, to the first one.
fn show_entries(model: &gio::ListStore, cards: &ShownCards, entries: &[&Entry]) {
    let shown: Vec<_> = model
        .iter::<glib::Object>()
        .map(|item| item.ok().as_ref().and_then(entry_of))
        .collect();
    let same_apps = shown.len() == entries.len()
        && shown.iter().zip(entries).all(|(shown, entry)| {
            shown
                .as_ref()
                .is_some_and(|shown| first_key(shown) == first_key(entry))
        });
    if !same_apps {
        let items: Vec<_> = entries
            .iter()
            .map(|&entry| glib::BoxedAnyObject::new(entry.clone()))
            .collect();
        model.splice(0, model.n_items(), &items);
        return;
    }
    for (position, (shown, &entry)) in (0..).zip(shown.iter().zip(entries)) {
        if shown.as_ref() != Some(entry) {
            let Some(item) = model.item(position) else {
                continue;
            };
            if let Some(boxed) = item.downcast_ref::<glib::BoxedAnyObject>() {
                boxed.replace(entry.clone());
                cards.update(&item, entry);
            }
        }
    }
}

/// A grid given other items would keep its place among them. `scroll_to`
/// alone can stop a row short (GTK 4.20), and the adjustment alone is
/// overruled by the grid's own place.
fn scroll_to_top(grid: &gtk::GridView) {
    if let Some(adjustment) = grid.vadjustment() {
        adjustment.set_value(0.0);
    }
    if grid.model().is_some_and(|model| model.n_items() > 0) {
        grid.scroll_to(0, gtk::ListScrollFlags::NONE, None);
    }
}

/// Opens the page of the app that has the offer `app`.
fn show_app(inner: &Rc<Inner>, app: &OfferKey, from: &'static str) {
    let chosen = find(&inner.entries.borrow(), app)
        .and_then(|entry| default_offer(entry))
        .map_or_else(|| app.clone(), |offer| offer.key.clone());
    inner.current_app.replace(Some(Shown {
        offers: vec![app.clone()],
        chosen,
    }));
    inner.pages.show_app(from);
    fill_app_page(inner);
}

/// Puts the focus back on the card the user came from: a change makes the
/// front page's cards anew, and GTK would focus the first widget instead.
fn focus_card(inner: &Inner, shown: &Shown) {
    let focus = inner.root.root().and_then(|root| root.focus());
    if focus.is_some_and(|focus| focus.is_ancestor(&inner.search)) {
        return;
    }
    // Last the one that changes with what is installed.
    for section in [&inner.recommended, &inner.recent, &inner.installed] {
        let apps = section.apps.borrow();
        let position = apps.iter().position(|app| shown.offers.contains(app));
        let card = position
            .and_then(|position| i32::try_from(position).ok())
            .and_then(|position| section.cards.child_at_index(position))
            .and_then(|child| child.child());
        if let Some(card) = card {
            card.grab_focus();
            return;
        }
    }
}

/// Where the focus is among the children of `parent`.
fn focused_position(parent: &gtk::Box) -> Option<u32> {
    let focused = parent.focus_child()?;
    let children = parent.observe_children();
    let position = children
        .iter::<glib::Object>()
        .flatten()
        .position(|child| child == focused)?;
    u32::try_from(position).ok()
}

/// The label of the focused button in `parent`.
fn focused_label(parent: &gtk::Box) -> Option<glib::GString> {
    parent
        .focus_child()?
        .downcast::<gtk::Button>()
        .ok()?
        .label()
}

/// Focuses the button with `label`: others can come and go before it. When
/// its label changed, the one at `position`.
fn focus_button(parent: &gtk::Box, label: Option<&str>, position: Option<u32>) {
    let children = parent.observe_children();
    let same = children
        .iter::<glib::Object>()
        .flatten()
        .filter_map(|child| child.downcast::<gtk::Button>().ok())
        .find(|button| label.is_some() && button.label().as_deref() == label);
    match same {
        Some(button) => {
            button.grab_focus();
        }
        None => focus_position(parent, position),
    }
}

fn focus_position(parent: &gtk::Box, position: Option<u32>) {
    let child = position.and_then(|position| parent.observe_children().item(position));
    if let Some(child) = child.and_downcast::<gtk::Widget>() {
        child.grab_focus();
    }
}

fn fill_app_page(inner: &Rc<Inner>) {
    let page = &inner.pages.app;
    // Its widgets are made anew; the focus stays on the same one.
    let on_offer = focused_position(&page.offers);
    let on_action = focused_position(&page.actions);
    let action = focused_label(&page.actions);
    if fill_shown(inner) {
        focus_position(&page.offers, on_offer);
        focus_button(&page.actions, action.as_deref(), on_action);
    } else {
        // A reload can take the app away; go back where the user came from,
        // as the Back button would.
        inner.current_app.take();
        inner.pages.leave_app();
    }
}

/// Fills the page from the chosen source, or another one if that is gone;
/// false when no source has the app any more.
fn fill_shown(inner: &Rc<Inner>) -> bool {
    let entry = {
        let mut current = inner.current_app.borrow_mut();
        let Some(shown) = current.as_mut() else {
            return false;
        };
        let entries = inner.entries.borrow();
        // An AppImage goes by another key once it is installed or removed.
        if let (None, OfferKey::AppImage(key)) = (find(&entries, &shown.chosen), &shown.chosen) {
            let source = inner.appimage.borrow();
            let now = source.as_ref().and_then(|source| source.follow(key));
            if let Some(now) = now {
                shown.chosen = now;
            }
        }
        let entry = find(&entries, &shown.chosen)
            .or_else(|| shown.offers.iter().find_map(|app| find(&entries, app)));
        let Some(entry) = entry else {
            return false;
        };
        shown.offers = entry.offers.iter().map(|offer| offer.key.clone()).collect();
        if !shown.offers.contains(&shown.chosen) {
            let Some(offer) = default_offer(entry) else {
                return false;
            };
            shown.chosen = offer.key.clone();
        }
        (entry.clone(), shown.chosen.clone())
    };
    let (entry, chosen) = entry;
    let page = &inner.pages.app;
    let filled = match &chosen {
        OfferKey::System(package) => {
            let weak = Rc::downgrade(inner);
            let refresh = Rc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    refresh_marks(&inner);
                }
            });
            inner.system.fill(page, package, refresh)
        }
        OfferKey::Flatpak(key) => {
            let source = inner.flatpak.borrow().clone();
            source.is_some_and(|source| source.fill(page, key))
        }
        OfferKey::AppImage(key) => {
            let source = inner.appimage.borrow().clone();
            source.is_some_and(|source| source.fill(page, key))
        }
    };
    if filled && entry.offers.len() > 1 {
        add_choices(inner, &entry, &chosen);
    }
    filled
}

/// "Get it from": one choice for each offer.
fn add_choices(inner: &Rc<Inner>, entry: &Entry, chosen: &OfferKey) {
    let offers = &inner.pages.app.offers;
    offers.append(&heading("Get it from"));
    let mut group: Option<gtk::CheckButton> = None;
    for offer in &entry.offers {
        let choice = gtk::CheckButton::with_label(&offer_label(&offer.key, offer.installed));
        choice.set_group(group.as_ref());
        choice.set_active(offer.key == *chosen);
        let weak = Rc::downgrade(inner);
        let key = offer.key.clone();
        choice.connect_toggled(move |choice| {
            if !choice.is_active() {
                return;
            }
            // Later: this replaces the button that is reporting the click.
            let (weak, key) = (weak.clone(), key.clone());
            glib::idle_add_local_once(move || {
                if let Some(inner) = weak.upgrade() {
                    choose(&inner, key);
                }
            });
        });
        offers.append(&choice);
        group.get_or_insert(choice);
    }
    offers.set_visible(true);
}

fn offer_label(key: &OfferKey, installed: bool) -> String {
    let mut label = match key {
        OfferKey::System(package) => format!("System package {package}"),
        OfferKey::Flatpak(key) if key.branch.is_empty() => format!("Flatpak from {}", key.remote),
        OfferKey::Flatpak(key) => format!("Flatpak from {} ({})", key.remote, key.branch),
        OfferKey::AppImage(_) => "AppImage".to_string(),
    };
    if let OfferKey::Flatpak(key) = key {
        if !key.arch.is_empty() && key.arch != std::env::consts::ARCH {
            label.push_str(&format!(" for {}", key.arch));
        }
    }
    if installed {
        label.push_str(" · Installed");
    }
    label
}

/// Shows another offer of the app on the page, unless the page has moved on.
fn choose(inner: &Rc<Inner>, key: OfferKey) {
    match inner.current_app.borrow_mut().as_mut() {
        Some(shown) if shown.offers.contains(&key) => shown.chosen = key,
        _ => return,
    }
    fill_app_page(inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::package::{PackageObject, PkgMark, PkgState};
    use std::time::{Duration, Instant};

    /// Enough of one category to fill more than a window, and one of another.
    fn packages() -> Vec<Package> {
        let app = |name: String, desc: &str| Package {
            name,
            short_desc: desc.into(),
            state: PkgState::Upgradable,
            version_installed: Some("1".into()),
            version_available: Some("2".into()),
            ..Package::default()
        };
        let mut packages: Vec<_> = (0..90)
            .map(|n| app(format!("browser-{n:02}"), "A web browser"))
            .collect();
        packages.extend((0..90).map(|n| app(format!("player-{n:02}"), "A video player")));
        packages
    }

    fn discover(packages: &[Package]) -> (Discover, PackageStore) {
        let store = PackageStore::new();
        let objects: Vec<_> = packages.iter().cloned().map(PackageObject::new).collect();
        store.list().splice(0, 0, &objects);
        let discover = Discover::new(Rc::default());
        discover.connect_store(store.clone(), || {});
        discover.set_packages(packages);
        (discover, store)
    }

    fn system(package: &str) -> OfferKey {
        OfferKey::System(package.into())
    }

    fn in_window(discover: &Discover) -> gtk::Window {
        let window = gtk::Window::new();
        window.set_default_size(800, 500);
        window.set_child(Some(discover.widget()));
        window.present();
        window
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Lets GTK lay out and draw what was just changed. Counts frames, since
    /// a busy machine may not draw any in a fixed time.
    fn settle(discover: &Discover) {
        let frames = Rc::new(Cell::new(0));
        let counted = frames.clone();
        discover.widget().add_tick_callback(move |_, _| {
            counted.set(counted.get() + 1);
            if counted.get() < 10 {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
        let start = Instant::now();
        wait_until("ten frames", || {
            frames.get() >= 10 && start.elapsed() >= Duration::from_millis(200)
        });
    }

    fn scroll(grid: &gtk::GridView) -> f64 {
        grid.vadjustment().map_or(0.0, |adj| adj.value())
    }

    #[test]
    fn results_are_counted() {
        assert_eq!(results_title(0), "No results");
        assert_eq!(results_title(1), "1 application");
        assert_eq!(results_title(700), "700 applications");
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_mark_changes_only_its_card_and_keeps_the_place() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            show_category(inner, "Web");
            let grid = &inner.category_grid;
            wait_until("a long grid", || {
                grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
            });
            grid.vadjustment().unwrap().set_value(900.0);
            settle(&discover);
            let place = scroll(grid);
            assert!(place > 500.0, "{place}");
            let chips = || -> Vec<_> {
                let items = inner.category.iter::<glib::Object>().flatten();
                items
                    .map(|item| entry_of(&item).unwrap().offers[0].chip)
                    .collect()
            };
            let before = chips();

            store.set_mark("browser-40", PkgMark::Upgrade);
            discover.refresh_marks();
            settle(&discover);
            assert_eq!(scroll(grid), place);
            let after = chips();
            let changed: Vec<_> = (0..90).filter(|&i| before[i] != after[i]).collect();
            assert_eq!(changed, [40]);
            assert_eq!(after[40], Some(("Update queued", "chip-accent")));
            assert_eq!(shown_chip(grid, "browser-40"), "Update queued");
            assert_eq!(shown_chip(grid, "browser-41"), "Update available");

            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn another_category_or_search_starts_at_its_top() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, _store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            let go = |page: &str, second: bool| match (page, second) {
                ("category", false) => show_category(inner, "Web"),
                ("category", true) => show_category(inner, "Video"),
                (_, false) => set_query(inner, "browser"),
                (_, true) => set_query(inner, "player"),
            };
            for (page, grid) in [
                ("category", &inner.category_grid),
                ("results", &inner.results_grid),
            ] {
                // Also from further down, and while another page is shown.
                for (place, elsewhere) in [(900.0, false), (3000.0, false), (900.0, true)] {
                    go(page, false);
                    wait_until("a long grid", || {
                        grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
                    });
                    settle(&discover);
                    grid.vadjustment().unwrap().set_value(place);
                    settle(&discover);
                    assert!(scroll(grid) > 500.0);
                    if elsewhere {
                        inner.pages.stack.set_visible_child_name("explore");
                        settle(&discover);
                    }
                    go(page, true);
                    settle(&discover);
                    assert_eq!(scroll(grid), 0.0, "{page} from {place}, {elsewhere}");
                }
            }
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_app_page_button_queues_and_keeps_the_focus() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            show_app(inner, &system("browser-03"), "explore");
            let button = || {
                let first = inner.pages.app.actions.first_child();
                first.and_downcast::<gtk::Button>().unwrap()
            };
            wait_until("the page", || button().is_mapped());
            assert_eq!(button().label().as_deref(), Some("Update"));
            assert!(button().grab_focus());
            button().emit_clicked();
            assert_eq!(
                store.state_and_mark("browser-03"),
                Some((PkgState::Upgradable, PkgMark::Upgrade))
            );
            assert_eq!(button().label().as_deref(), Some("Cancel change"));
            assert!(inner.pages.app.note.is_visible());
            assert_eq!(
                gtk::prelude::GtkWindowExt::focus(&window),
                Some(button().upcast())
            );
            button().emit_clicked();
            assert_eq!(button().label().as_deref(), Some("Update"));
            assert!(!inner.pages.app.note.is_visible());
            window.destroy();
        });
    }

    fn focus_of(window: &gtk::Window) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(window)
    }

    /// The name on the card that has the focus.
    fn focused_card(window: &gtk::Window) -> Option<String> {
        let focus = focus_of(window)?;
        let root = focus.first_child().and_downcast::<gtk::Box>()?;
        AppCard::find(&root).map(|card| card.name.text().to_string())
    }

    /// The chip on the card of `name`, which must be on screen.
    fn shown_chip(grid: &gtk::GridView, name: &str) -> String {
        let mut cell = grid.first_child();
        while let Some(current) = cell {
            let root = current.first_child().and_downcast::<gtk::Box>();
            let card = root.as_ref().and_then(AppCard::find);
            if let Some(card) = card.filter(|card| card.name.text() == name) {
                return card.chip.text().to_string();
            }
            cell = current.next_sibling();
        }
        panic!("no card for {name}");
    }

    fn button_labelled(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            let mut inside = button.child();
            while let Some(child) = inside {
                if let Some(text) = child.downcast_ref::<gtk::Label>() {
                    return (text.text() == label).then(|| button.clone());
                }
                inside = child.first_child().or_else(|| child.next_sibling());
            }
            return None;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = button_labelled(&current, label) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    /// Queues or cancels the shown app's change, then leaves its page.
    fn queue_and_leave(discover: &Discover, by_escape: bool) {
        let pages = &discover.inner.pages;
        settle(discover);
        let button = pages.app.actions.first_child();
        let button = button.and_downcast::<gtk::Button>().unwrap();
        assert!(button.grab_focus());
        button.emit_clicked();
        settle(discover);
        if by_escape {
            assert!(discover.handle_escape());
        } else {
            let page = pages.stack.visible_child().unwrap();
            let back = button_labelled(&page, "Back").unwrap();
            assert!(back.grab_focus());
            back.emit_clicked();
        }
        settle(discover);
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn leaving_a_queued_app_returns_to_its_card() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, _store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            for page in ["category", "results"] {
                let grid = if page == "category" {
                    show_category(inner, "Web");
                    &inner.category_grid
                } else {
                    inner.search.set_text("browser");
                    set_query(inner, "browser");
                    &inner.results_grid
                };
                wait_until("a long grid", || {
                    grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
                });
                for by_escape in [false, true] {
                    grid.scroll_to(40, gtk::ListScrollFlags::FOCUS, None);
                    assert!(grid.grab_focus());
                    settle(&discover);
                    // Away from the edge, where merely showing it would put it.
                    let edge = scroll(grid);
                    grid.vadjustment().unwrap().set_value(edge + 120.0);
                    settle(&discover);
                    let place = scroll(grid);
                    assert!(place > 500.0 && place > edge, "{place}");
                    let card = focused_card(&window);
                    assert!(card.is_some());
                    grid.emit_by_name::<()>("activate", &[&40u32]);
                    queue_and_leave(&discover, by_escape);
                    let shown = inner.pages.stack.visible_child_name();
                    assert_eq!(shown.as_deref(), Some(page));
                    let now = scroll(grid);
                    assert!(
                        (now - place).abs() <= 1.0,
                        "{page}, Esc {by_escape}: {place} became {now}"
                    );
                    assert_eq!(focused_card(&window), card);
                }
            }
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn leaving_a_queued_app_returns_to_its_recommendation() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, _store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            let card = || {
                let child = inner.recommended.cards.child_at_index(1)?;
                child.child().and_downcast::<gtk::Button>()
            };
            wait_until("the front page", || card().is_some_and(|c| c.is_mapped()));
            assert!(card().unwrap().grab_focus());
            let name = focused_card(&window);
            assert!(name.is_some());
            card().unwrap().emit_clicked();
            queue_and_leave(&discover, false);
            assert_eq!(focused_card(&window), name);
            window.destroy();
        });
    }

    /// Typing a search on an app page, or opening another category later,
    /// must not send the focus to the app seen before.
    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn only_leaving_an_app_focuses_its_card() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, _store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            show_category(inner, "Web");
            settle(&discover);
            show_app(inner, &system("browser-40"), "category");
            settle(&discover);
            assert!(inner.search.grab_focus());
            set_query(inner, "browser");
            settle(&discover);
            assert!(focus_of(&window).is_some_and(|f| f.is_ancestor(&inner.search)));
            assert_eq!(scroll(&inner.results_grid), 0.0);
            set_query(inner, "");
            show_category(inner, "Web");
            settle(&discover);
            assert_eq!(scroll(&inner.category_grid), 0.0);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_refresh_keeps_the_focus_on_the_same_button() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, store) = discover(&packages());
            let window = in_window(&discover);
            let inner = &discover.inner;
            show_app(inner, &system("browser-03"), "explore");
            settle(&discover);
            let details = || inner.pages.app.actions.last_child().unwrap();
            assert!(details().grab_focus());
            store.set_mark("browser-40", PkgMark::Upgrade);
            discover.refresh_marks();
            settle(&discover);
            assert_eq!(focus_of(&window), Some(details()));
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_view_is_freed_when_dropped() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, _store) = discover(&packages());
            let window = in_window(&discover);
            show_category(&discover.inner, "Web");
            set_query(&discover.inner, "browser");
            show_app(&discover.inner, &system("browser-01"), "results");
            settle(&discover);
            window.destroy();
            drop(window);
            let weak = Rc::downgrade(&discover.inner);
            drop(discover);
            assert!(weak.upgrade().is_none());
        });
    }

    #[cfg(any(feature = "flatpak", feature = "appimage"))]
    fn buttons(inner: &Inner) -> Vec<String> {
        let children = inner.pages.app.actions.observe_children();
        let buttons = children.iter::<glib::Object>().flatten();
        buttons
            .filter_map(|b| b.downcast::<gtk::Button>().ok()?.label())
            .map(Into::into)
            .collect()
    }

    #[cfg(feature = "flatpak")]
    mod flatpaks {
        use super::*;
        use crate::backend::flatpak::{FlatpakApp, FlatpakStore};
        use crate::backend::flatpak_session::FlatpakScope;
        use crate::backend::session::Session;
        use crate::backend::transaction::DisconnectReason;

        /// Notes what would run instead of running it.
        #[derive(Default)]
        struct Recorder(RefCell<Vec<String>>);

        impl Session for Recorder {
            fn connect_log(&self, _f: Box<dyn Fn(&str)>) -> u64 {
                0
            }
            fn disconnect_log(&self, _id: u64) {}
            fn connect_disconnected(&self, _f: Box<dyn Fn(DisconnectReason)>) -> u64 {
                0
            }
            fn disconnect_disconnected(&self, _id: u64) {}
            fn run_batch(&self, commands: Vec<String>, _done: Box<dyn FnOnce(bool)>) {
                self.0.borrow_mut().extend(commands);
            }
        }

        const ID: &str = "org.gnome.Loupe";

        fn flatpak(id: &str, installed: bool) -> FlatpakApp {
            FlatpakApp {
                id: id.into(),
                name: "Loupe".into(),
                branch: "stable".into(),
                arch: "x86_64".into(),
                remote: "flathub".into(),
                installed,
                ..FlatpakApp::default()
            }
        }

        struct Setup {
            discover: Discover,
            flatpaks: FlatpakStore,
            packages: PackageStore,
            ran: Rc<Recorder>,
        }

        /// Loupe as a package and, once `flatpaks` answers, as a Flatpak.
        fn setup(state: PkgState) -> Setup {
            let loupe = Package {
                name: "loupe".into(),
                state,
                short_desc: "Pictures".into(),
                version_available: Some("1".into()),
                ..Package::default()
            };
            let (discover, packages) = discover(&[loupe]);
            let flatpaks = FlatpakStore::fixture();
            let ran = Rc::new(Recorder::default());
            let scope = Rc::new(Cell::new(FlatpakScope::System));
            discover.set_flatpak(FlatpakSource::new(flatpaks.clone(), ran.clone(), scope));
            Setup {
                discover,
                flatpaks,
                packages,
                ran,
            }
        }

        fn choices(inner: &Inner) -> Vec<gtk::CheckButton> {
            let children = inner.pages.app.offers.observe_children();
            children
                .iter::<glib::Object>()
                .flatten()
                .filter_map(|child| child.downcast().ok())
                .collect()
        }

        fn choose_flatpak(inner: &Inner) {
            choices(inner)[1].set_active(true);
            wait_until("the Flatpak", || {
                buttons(inner)
                    .iter()
                    .all(|label| label != "Package details")
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn an_app_with_two_sources_lets_you_choose() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                setup.flatpaks.answer(Ok(vec![flatpak(ID, false)]));
                assert_eq!(inner.entries.borrow().len(), 1);
                show_app(inner, &system("loupe"), "explore");
                assert_eq!(choices(inner).len(), 2);
                assert_eq!(buttons(inner), ["Install", "Package details"]);
                choose_flatpak(inner);
                assert_eq!(buttons(inner), ["Install Flatpak"]);
                // Another program with the same name stays another app.
                setup
                    .flatpaks
                    .answer(Ok(vec![flatpak("org.other.Loupe", false)]));
                assert_eq!(inner.entries.borrow().len(), 2);
                assert_eq!(buttons(inner), ["Install", "Package details"]);
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_reload_keeps_the_page_and_the_choice() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                let page = || inner.pages.stack.visible_child_name();
                show_app(inner, &system("loupe"), "explore");
                setup.flatpaks.answer(Ok(vec![flatpak(ID, false)]));
                assert_eq!(page().as_deref(), Some("app"));
                choose_flatpak(inner);
                setup.flatpaks.answer(Ok(vec![flatpak(ID, true)]));
                assert_eq!(page().as_deref(), Some("app"));
                assert_eq!(buttons(inner), ["Update", "Remove"]);
                assert!(choices(inner)[1].is_active());
                // Without its package and Flatpak the app is gone.
                setup.discover.set_packages(&[]);
                setup.flatpaks.answer(Ok(Vec::new()));
                assert_eq!(page().as_deref(), Some("explore"));
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn each_installed_source_has_its_own_remove() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::Installed);
                let inner = &setup.discover.inner;
                let window = in_window(&setup.discover);
                setup.flatpaks.answer(Ok(vec![flatpak(ID, true)]));
                show_app(inner, &system("loupe"), "explore");
                assert_eq!(buttons(inner), ["Remove", "Package details"]);
                choose_flatpak(inner);
                assert_eq!(buttons(inner), ["Update", "Remove"]);
                let remove = inner.pages.app.actions.last_child();
                remove.and_downcast::<gtk::Button>().unwrap().emit_clicked();
                assert!(setup.ran.0.borrow().is_empty(), "it must ask first");
                let question = gtk::Window::list_toplevels()
                    .into_iter()
                    .find(|top| top.is_visible() && *top != window)
                    .expect("a question");
                button_labelled(&question, "Remove").unwrap().emit_clicked();
                wait_until("the command", || !setup.ran.0.borrow().is_empty());
                assert_eq!(
                    *setup.ran.0.borrow(),
                    ["FLATPAK_REMOVE app/org.gnome.Loupe/x86_64/stable"]
                );
                assert_eq!(setup.packages.count_marked(), 0);
                for top in gtk::Window::list_toplevels() {
                    if let Ok(top) = top.downcast::<gtk::Window>() {
                        top.destroy();
                    }
                }
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_failed_flatpak_load_leaves_packages_usable() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                setup.flatpaks.answer(Err("no flatpak today"));
                let status = inner.head.last_child().unwrap();
                assert!(status.is_visible());
                assert!(button_labelled(&status, "Retry").unwrap().is_visible());
                show_app(inner, &system("loupe"), "explore");
                assert_eq!(buttons(inner), ["Install", "Package details"]);
                setup.flatpaks.answer(Ok(Vec::new()));
                assert!(!status.is_visible());
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn the_stable_branch_is_chosen_first() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                let beta = FlatpakApp {
                    branch: "beta".into(),
                    ..flatpak("org.a.A", false)
                };
                let apps = vec![beta.clone(), flatpak("org.a.A", false)];
                setup.flatpaks.answer(Ok(apps));
                let entries = inner.entries.borrow().clone();
                let offer = default_offer(entries.last().unwrap()).unwrap();
                let OfferKey::Flatpak(key) = &offer.key else {
                    panic!("not a Flatpak")
                };
                assert_eq!(key.branch, "stable");
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_category_is_sorted_by_name() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                let named = |id: &str, name: &str| FlatpakApp {
                    name: name.into(),
                    ..flatpak(id, false)
                };
                let apps = vec![named("org.a.A", "zebra"), named("org.b.B", "Ant")];
                setup.flatpaks.answer(Ok(apps));
                show_category(inner, "Uncategorized");
                let names: Vec<_> = (0..2)
                    .filter_map(|i| entry_of(&inner.category.item(i)?))
                    .map(|entry| entry.name)
                    .collect();
                assert_eq!(names, ["Ant", "zebra"]);
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn actions_wait_for_a_load_and_for_the_window() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                let inner = &setup.discover.inner;
                let _window = in_window(&setup.discover);
                let install = || {
                    let button = inner.pages.app.actions.first_child();
                    button.and_downcast::<gtk::Button>().unwrap()
                };
                setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", false)]));
                let key = inner.entries.borrow().last().and_then(first_key).cloned();
                show_app(inner, &key.unwrap(), "explore");
                setup.flatpaks.load_async();
                assert!(!install().is_sensitive(), "the list may be about to change");
                setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", false)]));
                assert!(install().is_sensitive());
                // The window is busy with another privileged action.
                let source = inner.flatpak.borrow().clone().unwrap();
                source.guard_system_actions(|| false, || {});
                install().emit_clicked();
                assert!(setup.ran.0.borrow().is_empty());
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn the_other_installation_leaves_nothing_behind() {
            crate::ui::run_on_gtk_thread(|| {
                let setup = setup(PkgState::NotInstalled);
                setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", true)]));
                assert_eq!(setup.discover.inner.entries.borrow().len(), 2);
                setup.flatpaks.set_scope(FlatpakScope::User);
                assert_eq!(setup.discover.inner.entries.borrow().len(), 1);
            });
        }
    }

    #[cfg(feature = "appimage")]
    mod appimages {
        use super::*;
        use crate::backend::appimage::{AppImageApp, InstallIdentity};
        use crate::backend::appimage_hub::HubApp;
        use crate::backend::appimage_update::{Release, UpdateCheck};

        fn installed(name: &str, version: &str) -> AppImageApp {
            let me = std::env::current_exe().unwrap();
            AppImageApp {
                name: name.into(),
                desktop_path: format!("/nonexistent/{name}.desktop").into(),
                appimage_path: me.clone(),
                version: version.into(),
                update_source: format!("github:me/{name}@latest:{name}-*.AppImage"),
                identity: InstallIdentity::for_fixture(&me),
                ..Default::default()
            }
        }

        fn hub(name: &str) -> HubApp {
            HubApp {
                name: name.into(),
                description: "A tool".into(),
                categories: vec!["Game".into()],
                author: None,
                license: None,
                icon: None,
                github: ("me".into(), name.into()),
            }
        }

        fn setup() -> (Discover, Rc<AppImageSource>) {
            let (discover, _) = discover(&[]);
            let source = AppImageSource::for_test();
            discover.set_appimage(source.clone());
            (discover, source)
        }

        fn open(inner: &Rc<Inner>, name: &str) {
            let app = {
                let entries = inner.entries.borrow();
                let entry = entries.iter().find(|entry| entry.name == name);
                first_key(entry.expect("the app is listed"))
                    .unwrap()
                    .clone()
            };
            show_app(inner, &app, "explore");
        }

        fn page(inner: &Inner) -> String {
            inner.pages.stack.visible_child_name().unwrap().into()
        }

        const INSTALLED: [&str; 4] = ["Open", "Check for Updates", "Launch Options…", "Remove"];

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn an_offline_catalogue_leaves_installed_apps_usable() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let inner = &discover.inner;
                source.set_for_test(Vec::new(), vec![installed("Tiled", "1")]);
                source.fail_for_test("no network");
                assert!(source.status().is_visible());
                render_explore(inner);
                assert!(inner.installed.cards.child_at_index(0).is_some());
                open(inner, "Tiled");
                assert_eq!(buttons(inner), INSTALLED);
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_page_follows_its_app_through_install_update_and_removal() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let inner = &discover.inner;
                let set = |apps| source.set_for_test(vec![hub("One"), hub("Two")], apps);
                set(Vec::new());
                assert_eq!(inner.entries.borrow().len(), 2);
                open(inner, "One");
                assert_eq!(buttons(inner), ["Install AppImage"]);
                for version in ["1", "2"] {
                    set(vec![installed("One", version)]);
                    assert_eq!(page(inner), "app");
                    assert_eq!(inner.pages.app.name.text(), "One");
                    assert_eq!(buttons(inner), INSTALLED);
                    assert!(has_label(inner.pages.app.tiles.upcast_ref(), version));
                }
                // Still in the catalogue, so it can be installed again.
                set(Vec::new());
                assert_eq!(page(inner), "app");
                assert_eq!(buttons(inner), ["Install AppImage"]);
                // An app from elsewhere is gone for good.
                set(vec![installed("Own", "1")]);
                open(inner, "Own");
                set(Vec::new());
                assert_eq!(page(inner), "explore");
            });
        }

        fn update() -> UpdateCheck {
            UpdateCheck::Available(Release {
                tag: String::new(),
                download_url: String::new(),
                revision: String::new(),
                sha256: None,
                size: None,
            })
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn the_focus_stays_on_its_button_when_update_comes_and_goes() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let inner = &discover.inner;
                let _window = in_window(&discover);
                let app = installed("Tiled", "1");
                source.set_for_test(Vec::new(), vec![app.clone()]);
                open(inner, "Tiled");
                let actions = &inner.pages.app.actions;
                let focused = || {
                    let button = actions.focus_child().and_downcast::<gtk::Button>();
                    button.and_then(|button| button.label()).unwrap_or_default()
                };
                let options = actions.observe_children().item(2);
                options.and_downcast::<gtk::Button>().unwrap().grab_focus();
                assert_eq!(focused(), "Launch Options…");
                source.checked_for_test(&app, update());
                assert_eq!(buttons(inner)[1], "Update");
                assert_eq!(focused(), "Launch Options…");
                source.checked_for_test(&app, UpdateCheck::UpToDate);
                assert_eq!(buttons(inner), INSTALLED);
                assert_eq!(focused(), "Launch Options…");
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn an_app_being_updated_can_only_be_opened() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let app = installed("Tiled", "1");
                source.set_for_test(Vec::new(), vec![app.clone()]);
                open(&discover.inner, "Tiled");
                source.updating_for_test(&app);
                let children = discover.inner.pages.app.actions.observe_children();
                let usable: Vec<_> = (0..children.n_items())
                    .filter_map(|i| children.item(i).and_downcast::<gtk::Button>())
                    .filter(gtk::Button::is_sensitive)
                    .filter_map(|button| button.label())
                    .collect();
                assert_eq!(usable, ["Open"]);
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn removing_one_of_two_copies_leaves_the_page() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let inner = &discover.inner;
                let copy = AppImageApp {
                    desktop_path: "/nonexistent/copy.desktop".into(),
                    ..installed("One", "2")
                };
                source.set_for_test(vec![hub("One")], vec![installed("One", "1"), copy.clone()]);
                open(inner, "One");
                source.set_for_test(vec![hub("One")], vec![copy]);
                assert_eq!(page(inner), "explore");
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn the_catalogue_is_not_recommended() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                source.set_for_test(vec![hub(FEATURED[0]), hub("Game")], Vec::new());
                assert_eq!(recommendations(&discover.inner.entries.borrow()).len(), 0);
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_missing_file_can_only_be_removed() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                let gone = AppImageApp {
                    identity: InstallIdentity::default(),
                    ..installed("Gone", "1")
                };
                source.set_for_test(Vec::new(), vec![gone]);
                open(&discover.inner, "Gone");
                assert_eq!(buttons(&discover.inner), ["Remove"]);
                let note = discover.inner.pages.app.note.text();
                assert!(note.starts_with("AppImage file is missing"), "{note}");
            });
        }

        #[test]
        #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
        fn a_dropped_discover_frees_its_appimages() {
            crate::ui::run_on_gtk_thread(|| {
                let (discover, source) = setup();
                source.set_for_test(vec![hub("One")], vec![installed("Own", "1")]);
                open(&discover.inner, "Own");
                let (inner, weak) = (Rc::downgrade(&discover.inner), Rc::downgrade(&source));
                drop((discover, source));
                assert!(inner.upgrade().is_none());
                assert!(weak.upgrade().is_none());
            });
        }

        fn has_label(widget: &gtk::Widget, text: &str) -> bool {
            widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == text)
                || std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
                    .any(|child| has_label(&child, text))
        }
    }
}
