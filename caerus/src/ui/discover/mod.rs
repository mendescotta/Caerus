// SPDX-License-Identifier: GPL-3.0-or-later
//! Store-style discovery: categories, recommendations, search and an
//! application page, over what every source offers.

mod app_page;
mod browse;
mod cards;
mod explore;
mod focus;
#[cfg(test)]
mod tests;

use crate::backend::package::Package;
use crate::backend::package_store::PackageStore;
use crate::ui::discover_appimage::AppImageSource;
use crate::ui::discover_flatpak::FlatpakSource;
use crate::ui::discover_items::{merge, Entry, OfferKey};
use crate::ui::discover_system::{OpenPackage, SystemSource};
use crate::ui::store_parts::{clamped, grid, heading, StorePages};
use crate::ui::widgets::{EmptyState, PageHeader};
#[cfg(test)]
use app_page::show_app;
use app_page::{fill_app_page, focus_card};
#[cfg(test)]
use browse::show_category;
use browse::{set_query, update_category, update_results};
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub(crate) use cards::set_entry_icon;
use cards::{entry_grid, set_columns, ShownCards};
use explore::{flatpak_id, render_explore, Section};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The app on the app page: how it can be had, and the way chosen there.
struct Shown {
    offers: Vec<OfferKey>,
    chosen: OfferKey,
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
pub(crate) struct Discover {
    inner: Rc<Inner>,
}

impl Discover {
    pub(crate) fn new(open: OpenPackage) -> Self {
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

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub(crate) fn set_flatpak(&self, source: Rc<FlatpakSource>) {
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

    pub(crate) fn set_appimage(&self, source: Rc<AppImageSource>) {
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

    pub(crate) fn focus_search(&self) {
        self.inner.search.grab_focus();
    }

    /// Lets the application page queue changes in the shared store.
    pub(crate) fn connect_store(&self, store: PackageStore, on_marks_changed: impl Fn() + 'static) {
        self.inner.system.connect_store(store, on_marks_changed);
    }

    /// Marks can change elsewhere (package table, pending bar); keep the
    /// visible application page and badges in step.
    /// Called on every status-bar update while Discover is shown; it only
    /// touches cards and the app page when a catalog app's mark changed.
    pub(crate) fn refresh_marks(&self) {
        refresh_marks(&self.inner);
    }

    pub(crate) fn set_narrow(&self, narrow: bool) {
        if self.inner.narrow.replace(narrow) != narrow {
            set_columns(&self.inner);
        }
    }

    pub(crate) fn set_packages(&self, packages: &[Package]) {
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
    pub(crate) fn handle_escape(&self) -> bool {
        let query = self.inner.query.borrow().clone();
        self.inner.pages.escape(&self.inner.search, &query)
    }

    #[cfg(test)]
    pub(crate) fn show_for_test(&self, category: &str, package: &str) -> bool {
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
    pub(crate) fn available_count(&self) -> usize {
        self.inner.entries.borrow().len()
    }

    #[cfg(test)]
    pub(crate) fn smoke_test_sections_and_search(&self, packages: &[Package]) {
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

/// Stands for the app: its first offer stays the first when others come or go.
fn first_key(entry: &Entry) -> Option<&OfferKey> {
    entry.offers.first().map(|offer| &offer.key)
}

fn find<'a>(entries: &'a [Entry], app: &OfferKey) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|entry| entry.offers.iter().any(|offer| offer.key == *app))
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
