// SPDX-License-Identifier: GPL-3.0-or-later
//! The first page: recommended and recent apps, and the categories.
use super::app_page::show_app;
use super::browse::show_category;
use super::cards::fill_card;
use super::{find, first_key, Inner};
use crate::ui::catalog::{category_icon, CATEGORIES, FEATURED};
use crate::ui::discover_items::{installed, Entry, Icon, OfferKey, Source};
use crate::ui::store_parts::{card_button, category_tile, clear_flow, grid, heading};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Front-page recommendations are capped so the page stays a quick overview.
const MAX_RECOMMENDED: usize = 12;

/// A titled group of cards on Explore, hidden while empty.
pub(super) struct Section {
    title: gtk::Label,
    pub(super) cards: gtk::FlowBox,
    /// The app behind each card.
    pub(super) apps: RefCell<Vec<OfferKey>>,
}

impl Section {
    pub(super) fn new(page: &gtk::Box, title: &str) -> Self {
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

/// The Flatpak of the same program: a desktop file named like a Flatpak ID is
/// that app's own, wherever it was installed from.
pub(super) fn flatpak_id(entry: &Entry) -> Option<&'static str> {
    match entry.icon {
        Icon::Package { desktop, .. } => desktop.strip_suffix(".desktop"),
        _ => None,
    }
}

pub(super) fn render_explore(inner: &Rc<Inner>) {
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

pub(super) fn recommendations(entries: &[Entry]) -> Vec<&Entry> {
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
