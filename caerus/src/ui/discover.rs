//! Store-style discovery: categories, recommendations, search and an
//! application page, over what every source offers.
use super::catalog::{category_style, CATEGORIES, FEATURED};
use super::discover_items::{default_offer, search, visible, Entry, Icon, OfferKey, Source};
use super::discover_system::{set_package_icon, OpenPackage, SystemSource};
use super::store_parts::{
    card_button, card_grid, category_tile, clamped, clear_flow, grid, heading, set_icon_tile,
    set_store_columns, AppCard, StorePages, CARD_ICON,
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
/// The sources Discover shows.
const SOURCES: &[Source] = &[Source::System];

struct Inner {
    root: gtk::Box,
    header: PageHeader,
    search: gtk::SearchEntry,
    pages: Rc<StorePages>,
    categories: gtk::FlowBox,
    recommended: gtk::FlowBox,
    empty: gtk::Label,
    no_results: EmptyState,
    results: gio::ListStore,
    results_cards: Rc<ShownCards>,
    results_grid: gtk::GridView,
    category: gio::ListStore,
    category_cards: Rc<ShownCards>,
    category_grid: gtk::GridView,
    system: Rc<SystemSource>,
    entries: RefCell<Vec<Entry>>,
    /// The search as last reported by the entry, trimmed and in lower case.
    query: RefCell<String>,
    /// Empty until a category is opened.
    current_category: RefCell<String>,
    /// The package on the application page, while that page is open.
    current_app: RefCell<Option<String>>,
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
        let header = PageHeader::new("Discover", "Applications from your enabled repositories");
        head.append(header.widget());
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search applications…"));
        search.update_property(&[gtk::accessible::Property::Label("Search applications")]);
        search.add_css_class("discover-search");
        head.append(&search);
        root.append(&clamped(&head));

        let explore = gtk::Box::new(gtk::Orientation::Vertical, 14);
        explore.append(&heading("Categories"));
        let categories = grid(3);
        categories.add_css_class("category-grid");
        explore.append(&categories);
        let recommended_title = heading("Recommended");
        recommended_title.set_margin_top(10);
        explore.append(&recommended_title);
        let recommended = grid(3);
        explore.append(&recommended);
        let empty = gtk::Label::new(Some("Loading the local application catalog…"));
        empty.set_wrap(true);
        empty.add_css_class("dim-label");
        empty.set_margin_top(24);
        explore.append(&empty);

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
                recommended,
                empty,
                no_results,
                results,
                results_cards,
                results_grid,
                category,
                category_cards,
                category_grid,
                system: SystemSource::new(open),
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
                        if let Some(package) = left.filter(|_| page == "explore") {
                            focus_recommendation(&inner, &package);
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
        let known = self
            .inner
            .entries
            .borrow()
            .iter()
            .any(|entry| package_of(entry) == Some(package));
        if known {
            show_app(&self.inner, package, "explore");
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
            inner.recommended.first_child().is_none(),
            "hidden Discover must not build app widgets at startup"
        );
        assert_eq!(inner.results.n_items() + inner.category.n_items(), 0);
        render_explore(inner);
        assert!(inner.categories.child_at_index(0).is_some());
        assert!(inner.recommended.child_at_index(0).is_some());
        assert!(inner.recommended.child_at_index(2).is_none());
        show_category(inner, "Web");
        assert_eq!(page(), "category");
        assert_eq!(inner.category.n_items(), 1);
        show_app(inner, "firefox", "category");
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

        show_app(inner, "firefox", "explore");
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
            let package = entry_of(item).and_then(|entry| package_of(&entry).map(str::to_string));
            if let (Some(inner), Some(package)) = (weak.upgrade(), package) {
                show_app(&inner, &package, from);
            }
        },
    )
}

fn entry_of(item: &glib::Object) -> Option<Entry> {
    let item = item.downcast_ref::<glib::BoxedAnyObject>()?;
    item.try_borrow::<Entry>().ok().map(|entry| entry.clone())
}

fn package_of(entry: &Entry) -> Option<&str> {
    entry.offers.iter().find_map(|offer| match &offer.key {
        OfferKey::System(package) => Some(package.as_str()),
        _ => None,
    })
}

/// Sets every part of the card: grids reuse them.
fn fill_card(card: &AppCard, entry: &Entry) {
    if let Icon::Package { package, desktop } = &entry.icon {
        set_package_icon(&card.icon, CARD_ICON, package, desktop, entry.category);
    } else {
        let (symbol, accent) = category_style(entry.category);
        set_icon_tile(&card.icon, CARD_ICON, symbol, accent);
    }
    card.name.set_text(&entry.name);
    card.developer.set_text(&entry.developer);
    card.summary.set_text(&entry.summary);
    card.set_chip(default_offer(entry, SOURCES).and_then(|offer| offer.chip));
    card.set_tags(&[]);
    // The card cuts long texts off.
    card.root
        .set_tooltip_text(Some(&format!("{} · {}", entry.developer, entry.summary)));
}

fn set_columns(inner: &Inner) {
    set_store_columns(
        inner.narrow.get(),
        &[&inner.recommended],
        &inner.categories,
        &inner.pages.app.tiles,
    );
}

/// Brings every page up to date after a source changed.
fn refresh(inner: &Rc<Inner>) {
    inner.entries.replace(inner.system.entries());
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
    clear_flow(&inner.recommended);
    let entries = inner.entries.borrow();
    inner.empty.set_visible(entries.is_empty());
    inner.empty.set_text(
        "No catalog applications are available in your enabled repositories. \
         Browse Packages for the complete list.",
    );
    for &category in CATEGORIES {
        if !entries.iter().any(|entry| entry.category == category) {
            continue;
        }
        let (symbol, accent) = category_style(category);
        let weak = Rc::downgrade(inner);
        let tile = category_tile(category, symbol, accent, move || {
            if let Some(inner) = weak.upgrade() {
                show_category(&inner, category);
            }
        });
        inner.categories.insert(&tile, -1);
    }
    for entry in recommendations(&entries) {
        let Some(package) = package_of(entry).map(str::to_string) else {
            continue;
        };
        let weak = Rc::downgrade(inner);
        let card = card_button(
            &entry.name,
            |card| fill_card(card, entry),
            move || {
                if let Some(inner) = weak.upgrade() {
                    show_app(&inner, &package, "explore");
                }
            },
        );
        inner.recommended.insert(&card, -1);
    }
}

fn recommendations(entries: &[Entry]) -> Vec<&Entry> {
    let mut picks: Vec<&Entry> = FEATURED
        .iter()
        .filter_map(|name| entries.iter().find(|entry| entry.name == *name))
        .collect();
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
    let found = search(&entries, SOURCES, &inner.query.borrow());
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
    let found: Vec<_> = entries
        .iter()
        .filter(|entry| entry.category == *category && visible(entry, SOURCES))
        .collect();
    inner.pages.category_count.set_text(&if found.len() == 1 {
        "1 application available from your repositories".to_string()
    } else {
        format!(
            "{} applications available from your repositories",
            found.len()
        )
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
                .is_some_and(|shown| package_of(shown) == package_of(entry))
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

fn show_app(inner: &Rc<Inner>, package: &str, from: &'static str) {
    *inner.current_app.borrow_mut() = Some(package.to_string());
    inner.pages.show_app(from);
    fill_app_page(inner);
}

/// Puts the focus back on the recommendation the user came from: a change
/// makes those cards anew, and GTK would focus the first widget instead.
fn focus_recommendation(inner: &Inner, package: &str) {
    let focus = inner.root.root().and_then(|root| root.focus());
    if focus.is_some_and(|focus| focus.is_ancestor(&inner.search)) {
        return;
    }
    let position = recommendations(&inner.entries.borrow())
        .iter()
        .position(|entry| package_of(entry) == Some(package));
    let card = position
        .and_then(|position| i32::try_from(position).ok())
        .and_then(|position| inner.recommended.child_at_index(position))
        .and_then(|child| child.child());
    if let Some(card) = card {
        card.grab_focus();
    }
}

fn fill_app_page(inner: &Rc<Inner>) {
    let Some(package) = inner.current_app.borrow().clone() else {
        return;
    };
    let app = &inner.pages.app;
    // The buttons are made anew; the focus stays on the same one.
    let focused = app.actions.focus_child().and_then(|focused| {
        app.actions
            .observe_children()
            .iter::<glib::Object>()
            .flatten()
            .position(|button| button == focused)
    });
    let weak = Rc::downgrade(inner);
    let refresh = Rc::new(move || {
        if let Some(inner) = weak.upgrade() {
            refresh_marks(&inner);
        }
    });
    if !inner.system.fill(app, &package, refresh) {
        // A reload can remove the selected package from enabled repositories;
        // go back where the user came from, as the Back button would.
        inner.current_app.take();
        inner.pages.leave_app();
    } else if let Some(position) = focused.and_then(|position| u32::try_from(position).ok()) {
        let button = app.actions.observe_children().item(position);
        if let Some(button) = button.and_downcast::<gtk::Widget>() {
            button.grab_focus();
        }
    }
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
            show_app(inner, "browser-03", "explore");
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
                let child = inner.recommended.child_at_index(1)?;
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
            show_app(inner, "browser-40", "category");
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
            show_app(inner, "browser-03", "explore");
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
            show_app(&discover.inner, "browser-01", "results");
            settle(&discover);
            window.destroy();
            drop(window);
            let weak = Rc::downgrade(&discover.inner);
            drop(discover);
            assert!(weak.upgrade().is_none());
        });
    }
}
