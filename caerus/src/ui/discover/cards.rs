// SPDX-License-Identifier: GPL-3.0-or-later
//! The cards of the entries, kept up to date while they are shown.
use super::app_page::show_app;
use super::{first_key, Inner};
use crate::ui::catalog::category_icon;
use crate::ui::discover_appimage::show_icon;
use crate::ui::discover_items::{default_offer, Entry, Icon};
use crate::ui::discover_system::set_package_icon;
use crate::ui::store_parts::{
    card_grid, clear_icon_tile, set_icon_tile, set_store_columns, AppCard, CARD_ICON,
};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// The cards a grid has made, each with the item it last showed.
#[derive(Default)]
pub(super) struct ShownCards(RefCell<Vec<(glib::WeakRef<gtk::Box>, glib::WeakRef<glib::Object>)>>);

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
pub(super) fn entry_grid(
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

pub(super) fn entry_of(item: &glib::Object) -> Option<Entry> {
    let item = item.downcast_ref::<glib::BoxedAnyObject>()?;
    item.try_borrow::<Entry>().ok().map(|entry| entry.clone())
}

/// Sets every part of the card: grids reuse them.
pub(super) fn fill_card(card: &AppCard, entry: &Entry) {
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
pub(crate) fn set_entry_icon(image: &gtk::Image, size: i32, entry: &Entry) {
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

pub(super) fn set_columns(inner: &Inner) {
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

/// Makes `model` hold `entries`. While they are the same apps, the items stay
/// and only changed cards are filled again: replacing the item of the focused
/// card would send the focus, and the scroll position, to the first one.
pub(super) fn show_entries(model: &gio::ListStore, cards: &ShownCards, entries: &[&Entry]) {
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
pub(super) fn scroll_to_top(grid: &gtk::GridView) {
    if let Some(adjustment) = grid.vadjustment() {
        adjustment.set_value(0.0);
    }
    if grid.model().is_some_and(|model| model.n_items() > 0) {
        grid.scroll_to(0, gtk::ListScrollFlags::NONE, None);
    }
}
