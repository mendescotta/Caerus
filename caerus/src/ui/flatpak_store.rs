//! Store-style browsing for Flatpak apps, in the manner of Flathub: an
//! Explore page (installed apps, categories, new and updated apps), card
//! grids for a category or a search, and a page per app. Built from the
//! same pieces as Discover, so the two read as one design.
use super::store_parts::{
    back_button, clamped_page, clear_flow, grid, heading, set_store_columns, symbolic_or_fallback,
    tile, AppCard,
};
use crate::backend::flatpak::{
    install_command, remove_command, update_command, FlatpakApp, FlatpakAppObject,
};
use crate::backend::flatpak_appstream::{section, SECTIONS};
use crate::ui::dialog_util::{confirm, Confirm, Line};
use crate::ui::workflows::{run_store_escape, store_escape_action, StoreEscape};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Runs a Flatpak command (`FLATPAK_INSTALL …`) for the store, with the
/// clicked button for a parent window and a dialog title.
pub type Action = Rc<dyn Fn(&gtk::Button, String, &'static str)>;

/// How many apps "New & Updated" shows.
const RECENT: usize = 12;

fn app_of(obj: &glib::Object) -> FlatpakApp {
    obj.downcast_ref::<FlatpakAppObject>()
        .map(FlatpakAppObject::app)
        .unwrap_or_default()
}

/// An app's identity in the catalogue: the same ID can come from two
/// remotes or on two branches.
fn key(app: &FlatpakApp) -> (String, String, String, String) {
    (
        app.id.clone(),
        app.arch.clone(),
        app.branch.clone(),
        app.remote.clone(),
    )
}

fn display_name(app: &FlatpakApp) -> &str {
    if !app.name.is_empty() {
        return &app.name;
    }
    match app.meta.as_deref().map(|m| m.name.as_str()) {
        Some(name) if !name.is_empty() => name,
        _ => &app.id,
    }
}

fn summary(app: &FlatpakApp) -> &str {
    app.meta
        .as_deref()
        .map(|m| m.summary.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&app.id)
}

fn developer(app: &FlatpakApp) -> String {
    match app.meta.as_deref().map(|m| m.developer.as_str()) {
        Some(dev) if !dev.is_empty() => dev.to_string(),
        _ => app.remote.clone(),
    }
}

fn app_section(app: &FlatpakApp) -> Option<&'static str> {
    section(&app.meta.as_deref()?.categories)
}

/// The AppStream icon, else the installed app's exported icon, else a
/// generic one.
fn set_app_icon(image: &gtk::Image, app: &FlatpakApp) {
    if let Some(path) = app.meta.as_deref().and_then(|m| m.icon.as_ref()) {
        image.set_from_gicon(&gio::FileIcon::new(&gio::File::for_path(path)));
        return;
    }
    let themed = gtk::gdk::Display::default()
        .is_some_and(|d| gtk::IconTheme::for_display(&d).has_icon(&app.id));
    image.set_icon_name(Some(if themed {
        &app.id
    } else {
        "application-x-executable"
    }));
}

fn human_size(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
}

fn fill_card(card: &AppCard, app: &FlatpakApp) {
    set_app_icon(&card.icon, app);
    card.name.set_text(display_name(app));
    card.developer.set_text(&developer(app));
    card.summary.set_text(summary(app));
    card.chip.set_visible(app.installed);
    card.root
        .set_tooltip_text(Some(&format!("{} · {}", app.id, app.remote)));
}

/// A virtualized card grid over `model`; activating a card opens its app.
fn card_grid(
    inner: &Rc<Inner>,
    model: &impl IsA<gio::ListModel>,
    from: &'static str,
) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&AppCard::new().root));
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(obj), Some(card)) = (
            item.item(),
            item.child()
                .and_downcast::<gtk::Box>()
                .as_ref()
                .and_then(AppCard::find),
        ) {
            fill_card(&card, &app_of(&obj));
        }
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
        let (Some(inner), Some(obj)) =
            (weak.upgrade(), view.model().and_then(|m| m.item(position)))
        else {
            return;
        };
        show_app(&inner, &app_of(&obj), from);
    });
    view
}

/// A card as a button, for the small Explore sections.
fn card_button(inner: &Rc<Inner>, app: &FlatpakApp) -> gtk::Button {
    let card = AppCard::new();
    fill_card(&card, app);
    card.root.remove_css_class("app-card");
    let button = gtk::Button::new();
    button.set_child(Some(&card.root));
    button.add_css_class("app-card");
    button.update_property(&[gtk::accessible::Property::Label(display_name(app))]);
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

struct AppPage {
    icon: gtk::Image,
    name: gtk::Label,
    developer: gtk::Label,
    chip: gtk::Label,
    primary: gtk::Button,
    update: gtk::Button,
    summary: gtk::Label,
    description: gtk::Label,
    tiles: gtk::FlowBox,
    links: gtk::FlowBox,
}

struct Inner {
    root: gtk::Stack,
    list: gio::ListStore,
    action: Action,
    installed_title: gtk::Label,
    installed: gtk::FlowBox,
    categories: gtk::FlowBox,
    recent_title: gtk::Label,
    recent: gtk::FlowBox,
    no_details: gtk::Label,
    query: RefCell<String>,
    results_title: gtk::Label,
    results_filter: gtk::CustomFilter,
    results_sorter: gtk::CustomSorter,
    results: gtk::SortListModel,
    category: RefCell<&'static str>,
    category_title: gtk::Label,
    category_count: gtk::Label,
    category_filter: gtk::CustomFilter,
    category_model: gtk::FilterListModel,
    app: AppPage,
    current_app: RefCell<Option<(String, String, String, String)>>,
    app_return: Cell<&'static str>,
    dirty: Cell<bool>,
}

/// The Flatpak store view: what the Flatpak page shows once its catalogue
/// has loaded.
#[derive(Clone)]
pub struct StoreView {
    inner: Rc<Inner>,
}

impl StoreView {
    pub fn new(list: gio::ListStore, action: Action) -> Self {
        let root = gtk::Stack::new();
        root.set_transition_type(gtk::StackTransitionType::Crossfade);
        root.set_hhomogeneous(false);
        root.set_vhomogeneous(false);
        root.add_css_class("discover");

        // Explore.
        let explore = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let installed_title = heading("Installed");
        explore.append(&installed_title);
        let installed = grid(3);
        explore.append(&installed);
        let categories_title = heading("Categories");
        categories_title.set_margin_top(10);
        explore.append(&categories_title);
        let categories = grid(3);
        categories.add_css_class("category-grid");
        explore.append(&categories);
        let recent_title = heading("New & Updated");
        recent_title.set_margin_top(10);
        explore.append(&recent_title);
        let recent = grid(3);
        explore.append(&recent);
        let no_details = gtk::Label::new(Some(
            "App details appear once Flatpak has downloaded this installation's AppStream data.",
        ));
        no_details.set_wrap(true);
        no_details.add_css_class("dim-label");
        no_details.set_margin_top(12);
        explore.append(&no_details);
        root.add_named(&clamped_page(&explore), Some("explore"));

        // Search results.
        let results_filter = gtk::CustomFilter::new(|_| true);
        let results_sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
        let results = gtk::SortListModel::new(
            Some(gtk::FilterListModel::new(
                Some(list.clone()),
                Some(results_filter.clone()),
            )),
            Some(results_sorter.clone()),
        );
        let results_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        results_page.add_css_class("discover-clamp");
        let results_title = heading("");
        results_page.append(&results_title);

        // A category.
        let category_filter = gtk::CustomFilter::new(|_| true);
        let by_name = gtk::CustomSorter::new(|a, b| {
            let (a, b) = (app_of(a), app_of(b));
            display_name(&a)
                .to_lowercase()
                .cmp(&display_name(&b).to_lowercase())
                .into()
        });
        let category_model = gtk::FilterListModel::new(
            Some(gtk::SortListModel::new(Some(list.clone()), Some(by_name))),
            Some(category_filter.clone()),
        );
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

        // One app.
        let app_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let app_back = back_button("Back");
        app_box.append(&app_back);
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        hero.add_css_class("app-hero");
        let app_icon = gtk::Image::new();
        app_icon.set_pixel_size(128);
        app_icon.set_valign(gtk::Align::Center);
        hero.append(&app_icon);
        let identity = gtk::Box::new(gtk::Orientation::Vertical, 4);
        identity.set_hexpand(true);
        identity.set_valign(gtk::Align::Center);
        let app_name = gtk::Label::new(None);
        app_name.set_xalign(0.0);
        app_name.set_wrap(true);
        app_name.add_css_class("title-1");
        identity.append(&app_name);
        let app_developer = gtk::Label::new(None);
        app_developer.set_xalign(0.0);
        app_developer.set_selectable(true);
        app_developer.add_css_class("dim-label");
        identity.append(&app_developer);
        let app_chip = gtk::Label::new(None);
        app_chip.add_css_class("chip");
        app_chip.set_halign(gtk::Align::Start);
        app_chip.set_margin_top(4);
        identity.append(&app_chip);
        hero.append(&identity);
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
        actions.set_valign(gtk::Align::Center);
        let primary = gtk::Button::with_label("Install");
        primary.add_css_class("pill-button");
        actions.append(&primary);
        let update = gtk::Button::with_label("Update");
        update.add_css_class("pill-button");
        actions.append(&update);
        hero.append(&actions);
        app_box.append(&hero);
        app_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let app_summary = gtk::Label::new(None);
        app_summary.set_xalign(0.0);
        app_summary.set_wrap(true);
        app_summary.add_css_class("title-3");
        app_box.append(&app_summary);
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
        root.add_named(&clamped_page(&app_box), Some("app"));

        let inner = Rc::new(Inner {
            root,
            list,
            action,
            installed_title,
            installed,
            categories,
            recent_title,
            recent,
            no_details,
            query: RefCell::default(),
            results_title,
            results_filter,
            results_sorter,
            results,
            category: RefCell::new(""),
            category_title,
            category_count,
            category_filter,
            category_model,
            app: AppPage {
                icon: app_icon,
                name: app_name,
                developer: app_developer,
                chip: app_chip,
                primary,
                update,
                summary: app_summary,
                description,
                tiles,
                links,
            },
            current_app: RefCell::default(),
            app_return: Cell::new("explore"),
            dirty: Cell::new(true),
        });

        // The grids need `inner` for activation, so they are added now.
        let results_grid = card_grid(&inner, &inner.results, "results");
        results_page.append(&scrolled(&results_grid));
        inner.root.add_named(&results_page, Some("results"));
        let category_grid = card_grid(&inner, &inner.category_model, "category");
        category_page.append(&scrolled(&category_grid));
        inner.root.add_named(&category_page, Some("category"));

        let weak = Rc::downgrade(&inner);
        inner.results_filter.set_filter_func(move |obj| {
            let Some(inner) = weak.upgrade() else {
                return false;
            };
            let query = inner.query.borrow();
            matches_query(&app_of(obj), &query)
        });
        let weak = Rc::downgrade(&inner);
        inner.results_sorter.set_sort_func(move |a, b| {
            let Some(inner) = weak.upgrade() else {
                return gtk::Ordering::Equal;
            };
            let query = inner.query.borrow();
            let (a, b) = (app_of(a), app_of(b));
            (relevance(&a, &query), display_name(&a).to_lowercase())
                .cmp(&(relevance(&b, &query), display_name(&b).to_lowercase()))
                .into()
        });
        let weak = Rc::downgrade(&inner);
        inner.category_filter.set_filter_func(move |obj| {
            let Some(inner) = weak.upgrade() else {
                return false;
            };
            let category = *inner.category.borrow();
            app_section(&app_of(obj)) == Some(category)
        });

        for button in [&category_back, &app_back] {
            let weak = Rc::downgrade(&inner);
            button.connect_clicked(move |_| {
                let Some(inner) = weak.upgrade() else { return };
                let page = inner.root.visible_child_name().unwrap_or_default();
                let searching = !inner.query.borrow().is_empty();
                if let StoreEscape::Back(target) =
                    store_escape_action(&page, inner.app_return.get(), searching)
                {
                    inner.root.set_visible_child_name(target);
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            inner.app.primary.connect_clicked(move |button| {
                if let Some((inner, app)) = weak.upgrade().and_then(|i| current(&i).map(|a| (i, a)))
                {
                    if app.installed {
                        // Removal is destructive and, with a noninteractive
                        // CLI, starts the moment the batch runs: confirm first.
                        let command = remove_command(&app);
                        let detail = format!(
                            "{} {} ({}, from {}) and its runtime reference will be \
                             removed. Its user data is kept.",
                            app.name,
                            app.version,
                            if app.arch.is_empty() {
                                app.branch.clone()
                            } else {
                                format!("{} {}", app.arch, app.branch)
                            },
                            app.remote,
                        );
                        let parent = button.root().and_downcast::<gtk::Window>();
                        let action = inner.action.clone();
                        let button = button.clone();
                        let title = format!("Remove {}?", app.name);
                        let ask = Confirm {
                            title: &title,
                            body: &[Line::Text(&detail)],
                            action: "Remove",
                            destructive: true,
                        };
                        confirm(parent.as_ref(), &ask, move |confirmed| {
                            if confirmed {
                                action(&button, command, "Removing Flatpak App");
                            }
                        });
                    } else {
                        (inner.action)(button, install_command(&app), "Installing Flatpak App");
                    }
                }
            });
            let weak = Rc::downgrade(&inner);
            inner.app.update.connect_clicked(move |button| {
                if let Some((inner, app)) = weak.upgrade().and_then(|i| current(&i).map(|a| (i, a)))
                {
                    (inner.action)(button, update_command(&app), "Updating Flatpak App");
                }
            });
        }
        {
            // Weak both ways: the list outlives no one here, but its
            // handler must not keep the view alive.
            let weak = Rc::downgrade(&inner);
            inner.list.connect_items_changed(move |_, _, _, _| {
                if let Some(inner) = weak.upgrade() {
                    refresh(&inner);
                }
            });
            let weak = Rc::downgrade(&inner);
            inner.root.connect_map(move |_| {
                if let Some(inner) = weak.upgrade() {
                    if inner.dirty.get() {
                        render_explore(&inner);
                    }
                }
            });
        }
        refresh(&inner);
        let view = Self { inner };
        view.set_narrow(false);
        view
    }

    /// Matches the columns to the window width, as Discover does.
    pub fn set_narrow(&self, narrow: bool) {
        let inner = &self.inner;
        set_store_columns(
            narrow,
            &[&inner.installed, &inner.recent],
            &inner.categories,
            &inner.app.tiles,
        );
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.root.upcast_ref()
    }

    /// Searches as `entry` is typed in, and takes its Esc.
    pub fn bind_search(&self, entry: &gtk::SearchEntry) {
        let weak = Rc::downgrade(&self.inner);
        entry.connect_search_changed(move |entry| {
            if let Some(inner) = weak.upgrade() {
                StoreView { inner }.set_query(&entry.text());
            }
        });
        // A focused search entry keeps Esc to itself.
        let weak = Rc::downgrade(&self.inner);
        entry.connect_stop_search(move |entry| {
            if let Some(inner) = weak.upgrade() {
                StoreView { inner }.handle_escape(entry);
            }
        });
    }

    /// Goes back a page or clears the search in `entry`; false when there
    /// was nothing to do.
    pub fn handle_escape(&self, entry: &gtk::SearchEntry) -> bool {
        let inner = &self.inner;
        let query = inner.query.borrow().clone();
        run_store_escape(&inner.root, entry, inner.app_return.get(), &query)
    }

    /// Shows the apps matching `query`, or Explore when it is empty.
    fn set_query(&self, query: &str) {
        let inner = &self.inner;
        let query = query.trim().to_lowercase();
        if *inner.query.borrow() == query {
            return;
        }
        let searching = !query.is_empty();
        inner.query.replace(query);
        update_results(inner);
        inner
            .root
            .set_visible_child_name(if searching { "results" } else { "explore" });
    }
}

/// Re-filters the search results and retitles them.
fn update_results(inner: &Inner) {
    inner.results_filter.changed(gtk::FilterChange::Different);
    inner.results_sorter.changed(gtk::SorterChange::Different);
    inner
        .results_title
        .set_text(&match inner.results.n_items() {
            0 => "No apps match this search".to_string(),
            1 => "1 app".to_string(),
            n => format!("{n} apps"),
        });
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(child));
    scroller
}

/// Search order: names starting with the query, then names containing
/// it, then matches by ID or summary.
fn relevance(app: &FlatpakApp, query: &str) -> u8 {
    let name = display_name(app).to_lowercase();
    if name.starts_with(query) {
        0
    } else if name.contains(query) {
        1
    } else {
        2
    }
}

fn matches_query(app: &FlatpakApp, query: &str) -> bool {
    query.is_empty()
        || display_name(app).to_lowercase().contains(query)
        || app.id.to_lowercase().contains(query)
        || app
            .meta
            .as_deref()
            .is_some_and(|m| m.summary.to_lowercase().contains(query))
}

fn apps(inner: &Inner) -> Vec<FlatpakApp> {
    (0..inner.list.n_items())
        .filter_map(|i| inner.list.item(i))
        .map(|obj| app_of(&obj))
        .collect()
}

/// The app the app page shows, as the catalogue has it now.
fn current(inner: &Inner) -> Option<FlatpakApp> {
    let wanted = inner.current_app.borrow().clone()?;
    apps(inner).into_iter().find(|app| key(app) == wanted)
}

/// Brings every page up to date with the catalogue after a reload.
fn refresh(inner: &Rc<Inner>) {
    inner.dirty.set(true);
    if inner.root.is_mapped() {
        render_explore(inner);
    }
    if !inner.query.borrow().is_empty() {
        update_results(inner);
    }
    let category = *inner.category.borrow();
    if !category.is_empty() {
        fill_category(inner, category);
    }
    if inner.current_app.borrow().is_some() {
        match current(inner) {
            Some(app) => fill_app(inner, &app),
            // Removed, or installed under another key: back out of a page
            // for an app that is gone.
            None if inner.root.visible_child_name().as_deref() == Some("app") => {
                inner.root.set_visible_child_name(inner.app_return.get());
            }
            None => {}
        }
    }
}

fn render_explore(inner: &Rc<Inner>) {
    inner.dirty.set(false);
    let all = apps(inner);
    clear_flow(&inner.installed);
    let mut installed: Vec<_> = all.iter().filter(|app| app.installed).collect();
    installed.sort_by_key(|app| display_name(app).to_lowercase());
    for app in &installed {
        inner.installed.insert(&card_button(inner, app), -1);
    }
    inner.installed_title.set_visible(!installed.is_empty());
    inner.installed.set_visible(!installed.is_empty());

    clear_flow(&inner.categories);
    for (name, _, symbol, accent) in SECTIONS {
        if all.iter().any(|app| app_section(app) == Some(name)) {
            inner
                .categories
                .insert(&category_tile(inner, name, symbol, accent), -1);
        }
    }

    clear_flow(&inner.recent);
    let mut recent: Vec<_> = all
        .iter()
        .filter(|app| !app.installed)
        .filter(|app| {
            app.meta
                .as_deref()
                .is_some_and(|m| m.release_time > 0 && m.icon.is_some())
        })
        .collect();
    recent.sort_by_key(|app| std::cmp::Reverse(app.meta.as_deref().map_or(0, |m| m.release_time)));
    for app in recent.iter().take(RECENT) {
        inner.recent.insert(&card_button(inner, app), -1);
    }
    let has_details = all.iter().any(|app| app.meta.is_some());
    inner.recent_title.set_visible(!recent.is_empty());
    inner
        .no_details
        .set_visible(!has_details && !all.is_empty());
}

fn show_category(inner: &Rc<Inner>, name: &'static str) {
    fill_category(inner, name);
    inner.root.set_visible_child_name("category");
}

fn fill_category(inner: &Rc<Inner>, name: &'static str) {
    inner.category.replace(name);
    inner.category_filter.changed(gtk::FilterChange::Different);
    inner.category_title.set_text(name);
    let count = inner.category_model.n_items();
    inner.category_count.set_text(&if count == 1 {
        "1 app".to_string()
    } else {
        format!("{count} apps")
    });
}

fn show_app(inner: &Rc<Inner>, app: &FlatpakApp, from: &'static str) {
    inner.current_app.replace(Some(key(app)));
    inner.app_return.set(from);
    fill_app(inner, app);
    inner.root.set_visible_child_name("app");
    if let Some(scroller) = inner
        .root
        .child_by_name("app")
        .and_downcast::<gtk::ScrolledWindow>()
    {
        scroller.vadjustment().set_value(0.0);
    }
}

fn fill_app(inner: &Inner, app: &FlatpakApp) {
    let page = &inner.app;
    let meta = app.meta.as_deref();
    set_app_icon(&page.icon, app);
    page.name.set_text(display_name(app));
    page.developer.set_text(&developer(app));
    page.chip.set_text(if app.installed {
        "Installed"
    } else {
        "Available"
    });
    for class in ["chip-ok", "chip-accent"] {
        page.chip.remove_css_class(class);
    }
    page.chip.add_css_class(if app.installed {
        "chip-ok"
    } else {
        "chip-accent"
    });
    page.primary
        .set_label(if app.installed { "Remove" } else { "Install" });
    for class in ["suggested-action", "destructive-action"] {
        page.primary.remove_css_class(class);
    }
    page.primary.add_css_class(if app.installed {
        "destructive-action"
    } else {
        "suggested-action"
    });
    page.update.set_visible(app.installed);
    page.summary.set_text(summary(app));
    let description = meta.map(|m| m.description.as_str()).unwrap_or_default();
    page.description.set_text(description);
    page.description.set_visible(!description.is_empty());

    clear_flow(&page.tiles);
    // An installed app shows the version it has, not the remote's newest.
    let latest = meta
        .map(|m| m.release_version.as_str())
        .filter(|v| !v.is_empty());
    let (version, caption) = match (app.installed, app.version.as_str(), latest) {
        (true, installed, _) if !installed.is_empty() => (installed, "Installed version"),
        (_, _, Some(latest)) => (latest, "Latest version"),
        (_, listed, None) if !listed.is_empty() => (listed, "Version"),
        _ => ("Unknown", "Version"),
    };
    page.tiles.insert(
        &tile("software-update-available-symbolic", version, caption),
        -1,
    );
    if app.installed_size > 0 {
        page.tiles.insert(
            &tile(
                "drive-harddisk-symbolic",
                &human_size(app.installed_size),
                "Installed size",
            ),
            -1,
        );
    }
    let source = if app.branch.is_empty() {
        app.remote.clone()
    } else {
        format!("{} · {}", app.remote, app.branch)
    };
    page.tiles
        .insert(&tile("network-server-symbolic", &source, "Source"), -1);
    if let Some(license) = meta.map(|m| m.license.as_str()).filter(|l| !l.is_empty()) {
        page.tiles
            .insert(&tile("text-x-generic-symbolic", license, "License"), -1);
    }
    while let Some(child) = page.links.child_at_index(0) {
        page.links.remove(&child);
    }
    let links = meta.map_or(&[][..], |m| m.links.as_slice());
    for (kind, url) in links {
        page.links
            .insert(&crate::ui::widgets::link_or_text(url, kind.label()), -1);
    }
    page.links.set_visible(!links.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::flatpak_appstream::AppMeta;
    use std::sync::Arc;

    fn app(name: &str, summary: &str) -> FlatpakApp {
        FlatpakApp {
            id: format!("org.example.{name}"),
            name: name.into(),
            remote: "flathub".into(),
            meta: Some(Arc::new(AppMeta {
                summary: summary.into(),
                categories: vec!["Graphics".into()],
                ..Default::default()
            })),
            ..Default::default()
        }
    }

    #[test]
    fn store_selection_distinguishes_architectures() {
        let app = FlatpakApp {
            arch: "x86_64".into(),
            ..FlatpakApp::default()
        };
        let other = FlatpakApp {
            arch: "aarch64".into(),
            ..app.clone()
        };
        assert_ne!(key(&app), key(&other));
    }

    #[test]
    fn search_matches_name_id_and_summary() {
        let paint = app("Paint", "Draw pictures");
        assert!(matches_query(&paint, "paint"));
        assert!(matches_query(&paint, "org.example"));
        assert!(matches_query(&paint, "pictures"));
        assert!(!matches_query(&paint, "spreadsheet"));
    }

    #[test]
    fn names_starting_with_the_query_rank_first() {
        let q = "paint";
        assert_eq!(relevance(&app("Paintbrush", ""), q), 0);
        assert_eq!(relevance(&app("MyPaint", ""), q), 1);
        assert_eq!(relevance(&app("Krita", "Digital painting"), q), 2);
    }

    #[test]
    fn apps_without_details_still_read_sensibly() {
        let bare = FlatpakApp {
            id: "org.example.Bare".into(),
            remote: "flathub".into(),
            ..Default::default()
        };
        assert_eq!(display_name(&bare), "org.example.Bare");
        assert_eq!(summary(&bare), "org.example.Bare");
        assert_eq!(developer(&bare), "flathub");
        assert_eq!(app_section(&bare), None);
        assert_eq!(
            app_section(&app("Paint", "")),
            Some("Graphics & Photography")
        );
    }

    /// A view with one app and a search entry bound to it as the page binds it.
    fn searchable_view() -> (StoreView, gtk::SearchEntry, FlatpakApp) {
        let paint = app("Paint", "Draw pictures");
        let list = gio::ListStore::new::<FlatpakAppObject>();
        list.append(&FlatpakAppObject::new(paint.clone()));
        let view = StoreView::new(list, Rc::new(|_, _, _| {}));
        let entry = gtk::SearchEntry::new();
        view.bind_search(&entry);
        (view, entry, paint)
    }

    fn page(view: &StoreView) -> String {
        view.inner
            .root
            .visible_child_name()
            .unwrap_or_default()
            .into()
    }

    /// Runs the main loop past the entry's search delay.
    fn pump_past_search_delay() {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_keeps_the_search_when_leaving_an_app_page() {
        crate::ui::run_on_gtk_thread(|| {
            let (view, entry, paint) = searchable_view();
            entry.set_text("paint");
            pump_past_search_delay();
            assert_eq!(page(&view), "results");
            show_app(&view.inner, &paint, "results");

            // The key, as the focused entry reports it.
            entry.emit_by_name::<()>("stop-search", &[]);
            assert_eq!(page(&view), "results");
            assert_eq!(entry.text(), "paint");
            assert!(view.handle_escape(&entry));
            assert_eq!(page(&view), "explore");
            assert_eq!(entry.text(), "");
            assert!(!view.handle_escape(&entry));

            entry.set_text("  ");
            pump_past_search_delay();
            assert!(view.handle_escape(&entry));
            assert_eq!(entry.text(), "");
            assert!(!view.handle_escape(&entry));
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_right_after_typing_clears_and_stays_put() {
        crate::ui::run_on_gtk_thread(|| {
            let (view, entry, paint) = searchable_view();
            show_app(&view.inner, &paint, "explore");
            entry.set_text("paint");

            assert!(view.handle_escape(&entry));
            assert_eq!(entry.text(), "");
            pump_past_search_delay();
            assert_eq!(page(&view), "app", "a late search moved the page");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_undoes_an_edited_search_without_leaving_the_app_page() {
        crate::ui::run_on_gtk_thread(|| {
            let (view, entry, paint) = searchable_view();
            entry.set_text("paint");
            pump_past_search_delay();
            show_app(&view.inner, &paint, "results");
            // Typed: `set_text` empties the entry on the way.
            entry.insert_text("er", &mut 5);
            assert_eq!(entry.text(), "painter");

            assert!(view.handle_escape(&entry));
            pump_past_search_delay();
            assert_eq!(page(&view), "app");
            assert_eq!(entry.text(), "paint");
            assert!(view.handle_escape(&entry));
            assert_eq!(page(&view), "results");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_leaves_the_pages_alone_while_they_are_hidden() {
        crate::ui::run_on_gtk_thread(|| {
            let (view, entry, paint) = searchable_view();
            show_app(&view.inner, &paint, "explore");
            // As the page does while the catalogue is loading.
            let result_stack = gtk::Stack::new();
            let loading = gtk::Box::new(gtk::Orientation::Vertical, 0);
            result_stack.add_named(&loading, Some("loading"));
            result_stack.add_named(view.widget(), Some("list"));

            assert!(!view.handle_escape(&entry));
            assert_eq!(page(&view), "app");
        });
    }

    /// Renders Explore, a category, a search and an app page to
    /// `$CAERUS_SCREENSHOT_DIR/flatpak-*.png`, filled from this machine's
    /// Flathub AppStream data, for a visual check.
    #[test]
    #[ignore = "requires a GTK display and Flathub AppStream data; run with --ignored"]
    fn screenshot_store() {
        let Some(dir) = std::env::var_os("CAERUS_SCREENSHOT_DIR") else {
            return;
        };
        let data = crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share").unwrap();
        let appstream = crate::backend::flatpak_appstream::appstream_dir(
            &data.join("flatpak"),
            "flathub",
            std::env::consts::ARCH,
        );
        let Ok(catalogue) = crate::backend::flatpak_appstream::load(&appstream) else {
            return;
        };
        crate::ui::run_on_gtk_thread(move || {
            let list = gio::ListStore::new::<FlatpakAppObject>();
            let mut ids: Vec<_> = catalogue.keys().cloned().collect();
            ids.sort();
            for (i, id) in ids.iter().enumerate() {
                let meta = catalogue[id].clone();
                if meta.icon.is_none() {
                    continue;
                }
                list.append(&FlatpakAppObject::new(FlatpakApp {
                    id: id.clone(),
                    name: id.rsplit('.').next().unwrap_or(id).to_string(),
                    version: meta.release_version.clone(),
                    branch: "stable".into(),
                    arch: "x86_64".into(),
                    remote: "flathub".into(),
                    installed: i % 700 == 3,
                    installed_size: 84 << 20,
                    meta: Some(meta),
                }));
            }
            let action: Action = Rc::new(|_, _, _| {});
            let view = StoreView::new(list.clone(), action);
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
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(900);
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
                    .save_to_png(dir.join(format!("flatpak-{name}.png")))
                    .unwrap();
            };
            shoot("explore");
            if let Some(scroller) = view
                .inner
                .root
                .child_by_name("explore")
                .and_downcast::<gtk::ScrolledWindow>()
            {
                let adjustment = scroller.vadjustment();
                adjustment.set_value(adjustment.upper());
            }
            shoot("explore-bottom");
            view.inner.root.set_visible_child_name("explore");
            show_category(&view.inner, "Graphics & Photography");
            shoot("category");
            view.set_query("paint");
            shoot("search");
            let first = app_of(&view.inner.results.item(0).unwrap());
            show_app(&view.inner, &first, "results");
            shoot("app");
            window.destroy();
        });
    }
}
