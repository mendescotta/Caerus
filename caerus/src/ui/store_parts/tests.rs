// SPDX-License-Identifier: GPL-3.0-or-later
use super::app_page::{tile, PAGE_ICON};
use super::card::{card_button, card_grid, category_tile, AppCard};
use super::icon::{clear_icon_tile, set_icon_tile};
use super::pages::StorePages;
use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

fn page(pages: &StorePages) -> String {
    pages.stack.visible_child_name().unwrap_or_default().into()
}

fn strings(items: &[&str]) -> gtk::StringList {
    gtk::StringList::new(items)
}

fn text(obj: &glib::Object) -> String {
    obj.downcast_ref::<gtk::StringObject>()
        .map(|s| s.string().to_string())
        .unwrap_or_default()
}

fn empty_pages() -> Rc<StorePages> {
    let grid = || card_grid(&strings(&[]), |_, _| {}, |_| {});
    StorePages::new(
        &gtk::Box::new(gtk::Orientation::Vertical, 0),
        &grid(),
        &grid(),
    )
}

fn click_back(pages: &StorePages) {
    fn back(widget: &gtk::Widget) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            return Some(button.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = back(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    back(&pages.stack.visible_child().unwrap())
        .unwrap()
        .emit_clicked();
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn store_pages_return_where_they_came_from() {
    crate::ui::run_on_gtk_thread(|| {
        let pages = empty_pages();
        let search = gtk::SearchEntry::new();
        assert_eq!(page(&pages), "explore");

        pages.show_category();
        pages.show_app("category");
        assert_eq!(page(&pages), "app");
        assert!(pages.escape(&search, ""));
        assert_eq!(page(&pages), "category");
        pages.leave_app();
        assert_eq!(page(&pages), "category", "only the app page is left");
        assert!(pages.escape(&search, ""));
        assert_eq!(page(&pages), "explore");
        assert!(!pages.escape(&search, ""));

        pages.set_searching(true);
        assert_eq!(page(&pages), "results");
        let on_page = |label: &gtk::Label, name: &str| {
            label.is_ancestor(&pages.stack.child_by_name(name).unwrap())
        };
        assert!(on_page(&pages.results_title, "results"));
        assert!(on_page(&pages.category_title, "category"));
        assert!(on_page(&pages.category_count, "category"));
        pages.show_app("results");
        pages.leave_app();
        assert_eq!(page(&pages), "results");
        pages.set_searching(false);
        assert_eq!(page(&pages), "explore");
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn store_back_buttons_follow_the_search() {
    crate::ui::run_on_gtk_thread(|| {
        let pages = empty_pages();
        pages.show_category();
        pages.show_app("category");
        click_back(&pages);
        assert_eq!(page(&pages), "category");
        click_back(&pages);
        assert_eq!(page(&pages), "explore");

        pages.set_searching(true);
        pages.show_category();
        click_back(&pages);
        assert_eq!(page(&pages), "results");

        let weak = Rc::downgrade(&pages);
        drop(pages);
        assert!(weak.upgrade().is_none(), "the back buttons keep the pages");
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn opening_an_app_scrolls_its_page_to_the_top() {
    crate::ui::run_on_gtk_thread(|| {
        let pages = empty_pages();
        pages.app.description.set_text(&"line\n".repeat(200));
        let window = gtk::Window::new();
        window.set_default_size(600, 400);
        window.set_child(Some(&pages.stack));
        window.present();
        pages.show_app("explore");
        let adjustment = pages
            .stack
            .visible_child()
            .and_downcast::<gtk::ScrolledWindow>()
            .unwrap()
            .vadjustment();
        wait_until("the app page's layout", || {
            adjustment.upper() > adjustment.page_size() + 100.0
        });
        adjustment.set_value(100.0);
        pages.leave_app();
        pages.show_app("explore");
        assert_eq!(adjustment.value(), 0.0);
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn clearing_the_app_page_drops_its_actions() {
    crate::ui::run_on_gtk_thread(|| {
        let pages = empty_pages();
        let app = &pages.app;
        let ran = Rc::new(Cell::new(0));
        let count = ran.clone();
        let install = app.add_action("Install", Some("suggested-action"), move |_| {
            count.set(count.get() + 1);
        });
        let details = app.add_action("Package details", Some("flat"), |_| {});
        install.emit_clicked();
        assert_eq!(ran.get(), 1);
        assert!(install.has_css_class("suggested-action"));
        assert!(!details.has_css_class("suggested-action"));

        app.name.set_text("Paint");
        app.developer.set_text("Example");
        app.summary.set_text("Draw pictures");
        app.description.set_text("Brushes and layers");
        app.description.set_visible(false);
        app.set_links(&[("https://example.org", "Website")]);
        assert!(app.links.is_visible());
        app.set_note("Failed", true);
        assert!(app.note.is_visible());
        assert!(app.note.has_css_class("error"));
        app.set_chip(Some(("Installed", "chip-ok")));
        app.progress.set_visible(true);
        app.progress.set_fraction(0.5);
        app.tiles
            .insert(&tile("text-x-generic-symbolic", "MIT", "License"), -1);
        app.offers.append(&gtk::Label::new(Some("System")));
        app.offers.set_visible(true);
        set_icon_tile(&app.icon, PAGE_ICON, "folder-symbolic");

        app.clear();
        assert!(app.actions.first_child().is_none());
        assert!(app.links.first_child().is_none());
        assert!(!app.links.is_visible());
        assert!(!app.note.is_visible());
        assert!(!app.note.has_css_class("error"));
        assert!(!app.chip.is_visible());
        assert!(!app.progress.is_visible());
        assert!(app.tiles.first_child().is_none());
        assert!(app.offers.first_child().is_none());
        assert!(!app.offers.is_visible());
        for label in [&app.name, &app.developer, &app.summary, &app.description] {
            assert_eq!(label.text(), "");
        }
        assert_eq!(app.progress.fraction(), 0.0);
        assert_eq!(app.icon.width_request(), -1);
        assert_eq!(app.icon.icon_name(), None);
        assert_eq!(app.icon.pixel_size(), PAGE_ICON);
        app.description.set_text("The next app's");
        assert!(app.description.is_visible(), "hidden by the last app");
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn clearing_an_icon_tile_leaves_a_plain_image() {
    crate::ui::run_on_gtk_thread(|| {
        let image = gtk::Image::new();
        set_icon_tile(&image, 56, "folder-symbolic");
        assert_eq!(image.pixel_size(), 28);
        assert_eq!((image.width_request(), image.height_request()), (56, 56));

        clear_icon_tile(&image, 56);
        assert_eq!(image.pixel_size(), 56);
        assert_eq!((image.width_request(), image.height_request()), (-1, -1));
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn cards_replace_their_chip_and_tags() {
    crate::ui::run_on_gtk_thread(|| {
        let card = AppCard::new();
        card.set_chip(Some(("Update available", "chip-warn")));
        assert_eq!(card.chip.text(), "Update available");
        assert!(card.chip.has_css_class("chip"));
        assert!(card.chip.has_css_class("chip-warn"));
        assert!(!card.chip.has_css_class("chip-ok"));
        card.set_tags(&["System", "Flatpak"]);
        assert!(card.tags.is_visible());
        card.name.set_text("Paint");
        card.developer.set_text("Example");
        card.summary.set_text("Draw pictures");

        // As a grid finds a card it reuses.
        let found = AppCard::find(&card.root).unwrap();
        assert_eq!(found.icon, card.icon);
        assert_eq!(found.name.text(), "Paint");
        assert_eq!(found.developer.text(), "Example");
        assert_eq!(found.summary.text(), "Draw pictures");
        assert_eq!(found.chip.text(), "Update available");
        let card = found;
        card.set_tags(&["AppImage"]);
        let only = card
            .tags
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(only.text(), "AppImage");
        assert!(only.next_sibling().is_none());
        card.set_tags(&[]);
        assert!(!card.tags.is_visible());
        card.set_chip(None);
        assert!(!card.chip.is_visible());
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn card_grid_fills_and_opens_its_items() {
    crate::ui::run_on_gtk_thread(|| {
        let model = strings(&["one", "two"]);
        let filled = Rc::new(RefCell::new(Vec::new()));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let grid = card_grid(
            &model,
            {
                let filled = filled.clone();
                move |card, obj| {
                    card.name.set_text(&text(obj));
                    filled.borrow_mut().push(card.name.text().to_string());
                }
            },
            {
                let opened = opened.clone();
                move |obj| opened.borrow_mut().push(text(obj))
            },
        );
        let window = gtk::Window::new();
        window.set_default_size(800, 400);
        window.set_child(Some(&grid));
        window.present();
        wait_until("both cards", || {
            let filled = filled.borrow();
            ["one", "two"].iter().all(|n| filled.iter().any(|f| f == n))
        });
        grid.emit_by_name::<()>("activate", &[&1u32]);
        assert_eq!(*opened.borrow(), ["two"]);
        window.destroy();
    });
}

fn cards_in(widget: &gtk::Widget, found: &mut Vec<AppCard>) {
    if let Some(card) = widget
        .downcast_ref::<gtk::Box>()
        .filter(|root| root.has_css_class("app-card"))
        .and_then(AppCard::find)
    {
        found.push(card);
        return;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        cards_in(&current, found);
        child = current.next_sibling();
    }
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn a_reused_card_keeps_nothing_of_its_old_item() {
    crate::ui::run_on_gtk_thread(|| {
        let model = strings(&["marked one", "marked two"]);
        let grid = card_grid(
            &model,
            |card, obj| {
                let name = text(obj);
                card.name.set_text(&name);
                if name.starts_with("marked") {
                    card.set_chip(Some(("Installed", "chip-ok")));
                    card.set_tags(&["System"]);
                    set_icon_tile(&card.icon, CARD_ICON, "folder-symbolic");
                } else {
                    card.set_chip(None);
                    card.set_tags(&[]);
                    clear_icon_tile(&card.icon, CARD_ICON);
                }
            },
            |_| {},
        );
        let window = gtk::Window::new();
        window.set_default_size(800, 400);
        window.set_child(Some(&grid));
        window.present();
        let shown = |name: &str| {
            let mut cards = Vec::new();
            cards_in(grid.upcast_ref(), &mut cards);
            cards.into_iter().find(|card| card.name.text() == name)
        };
        wait_until("the first card", || shown("marked one").is_some());
        let old = shown("marked one").unwrap();
        assert!(old.chip.is_visible() && old.tags.is_visible());
        assert_eq!(old.icon.width_request(), CARD_ICON);

        model.splice(0, 2, &["plain one", "plain two"]);
        for name in ["plain one", "plain two"] {
            wait_until("the new cards", || shown(name).is_some());
            let card = shown(name).unwrap();
            assert!(!card.chip.is_visible());
            assert!(!card.chip.has_css_class("chip-ok"));
            assert!(!card.tags.is_visible());
            assert!(card.tags.first_child().is_none());
            assert_eq!(card.icon.width_request(), -1);
            assert_eq!(card.icon.pixel_size(), CARD_ICON);
        }
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn card_buttons_and_category_tiles_open_on_click() {
    crate::ui::run_on_gtk_thread(|| {
        let opened = Rc::new(Cell::new(0));
        let open = |by: i32| {
            let opened = opened.clone();
            move || opened.set(opened.get() + by)
        };
        let card = card_button("Paint", |card| card.name.set_text("Paint"), open(1));
        let root = card.child().and_downcast::<gtk::Box>().unwrap();
        assert_eq!(AppCard::find(&root).unwrap().name.text(), "Paint");
        assert!(card.has_css_class("app-card"));
        assert!(!root.has_css_class("app-card"), "one card background");
        card.emit_clicked();
        assert_eq!(opened.get(), 1);
        let tile = category_tile("Games", "folder-symbolic", open(10));
        tile.emit_clicked();
        assert_eq!(opened.get(), 11);
        for button in [&card, &tile] {
            assert!(gtk::test_accessible_has_property(
                button,
                gtk::AccessibleProperty::Label
            ));
        }
        assert!(!gtk::test_accessible_has_property(
            &gtk::Button::new(),
            gtk::AccessibleProperty::Label
        ));
    });
}
