// SPDX-License-Identifier: GPL-3.0-or-later
//! The search results and the page of a category.
use super::cards::{scroll_to_top, show_entries};
use super::Inner;
use crate::ui::discover_items::search;
use gtk::prelude::*;
use std::rc::Rc;

/// Shows the apps matching `query`, or Explore when it is empty.
pub(super) fn set_query(inner: &Rc<Inner>, query: &str) {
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

pub(super) fn update_results(inner: &Inner) {
    let entries = inner.entries.borrow();
    let found = search(&entries, &inner.query.borrow());
    inner
        .pages
        .results_title
        .set_text(&results_title(found.len()));
    inner.no_results.widget().set_visible(found.is_empty());
    show_entries(&inner.results, &inner.results_cards, &found);
}

pub(super) fn results_title(count: usize) -> String {
    match count {
        0 => "No results".to_string(),
        1 => "1 application".to_string(),
        n => format!("{n} applications"),
    }
}

pub(super) fn show_category(inner: &Rc<Inner>, category: &str) {
    inner.current_category.replace(category.to_string());
    inner.pages.category_title.set_text(category);
    update_category(inner);
    scroll_to_top(&inner.category_grid);
    inner.pages.show_category();
}

pub(super) fn update_category(inner: &Inner) {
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
