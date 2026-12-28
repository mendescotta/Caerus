// SPDX-License-Identifier: GPL-3.0-or-later
//! Moving between the first page, a category, the search and an app.
use super::app_page::AppPage;
use super::layout::{back_button, clamped_page, heading, scrolled};
use crate::ui::workflows::{run_store_escape, store_escape_action, StoreEscape};
use gtk::glib;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// A store's pages, "explore", "results", "category" and "app", and moving
/// between them.
pub(crate) struct StorePages {
    pub(crate) stack: gtk::Stack,
    pub(crate) app: AppPage,
    pub(crate) results_title: gtk::Label,
    pub(crate) category_title: gtk::Label,
    pub(crate) category_count: gtk::Label,
    app_scroller: gtk::ScrolledWindow,
    /// The page the app page was opened from.
    app_return: Cell<&'static str>,
    searching: Cell<bool>,
}

impl StorePages {
    /// `explore` gets the shared page width and scrolls; the grids scroll
    /// under their titles.
    pub(crate) fn new(
        explore: &impl IsA<gtk::Widget>,
        results: &gtk::GridView,
        category: &gtk::GridView,
    ) -> Rc<Self> {
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.add_css_class("discover");
        stack.add_named(&clamped_page(explore), Some("explore"));

        let results_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        results_page.add_css_class("discover-clamp");
        let results_title = heading("");
        results_page.append(&results_title);
        results_page.append(&scrolled(results));
        stack.add_named(&results_page, Some("results"));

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
        category_page.append(&scrolled(category));
        stack.add_named(&category_page, Some("category"));

        let app_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let app_back = back_button("Back");
        app_box.append(&app_back);
        let app = AppPage::new(&app_box);
        let app_scroller = clamped_page(&app_box);
        stack.add_named(&app_scroller, Some("app"));

        let pages = Rc::new(Self {
            stack,
            app,
            results_title,
            category_title,
            category_count,
            app_scroller,
            app_return: Cell::new("explore"),
            searching: Cell::new(false),
        });
        for button in [&category_back, &app_back] {
            let weak = Rc::downgrade(&pages);
            button.connect_clicked(move |_| {
                if let Some(pages) = weak.upgrade() {
                    pages.go_back();
                }
            });
        }
        pages
    }

    fn visible(&self) -> glib::GString {
        self.stack.visible_child_name().unwrap_or_default()
    }

    fn go_back(&self) {
        if let StoreEscape::Back(target) =
            store_escape_action(&self.visible(), self.app_return.get(), self.searching.get())
        {
            self.stack.set_visible_child_name(target);
        }
    }

    /// Shows the results, or Explore when nothing is searched for, whatever
    /// page is open. Call it when the search changes, not on a reload.
    pub(crate) fn set_searching(&self, searching: bool) {
        self.searching.set(searching);
        self.stack
            .set_visible_child_name(if searching { "results" } else { "explore" });
    }

    pub(crate) fn show_category(&self) {
        self.stack.set_visible_child_name("category");
    }

    /// Shows the app page from its top; Back returns to `from`.
    pub(crate) fn show_app(&self, from: &'static str) {
        self.app_return.set(from);
        self.stack.set_visible_child_name("app");
        self.app_scroller.vadjustment().set_value(0.0);
    }

    /// Backs out of the app page if it is showing, as when its app is gone.
    pub(crate) fn leave_app(&self) {
        if self.visible() == "app" {
            self.go_back();
        }
    }

    /// Does what Esc means here, and says whether that was anything.
    /// `reported` is the search the view was last told about.
    pub(crate) fn escape(&self, search: &gtk::SearchEntry, reported: &str) -> bool {
        run_store_escape(&self.stack, search, self.app_return.get(), reported)
    }
}
