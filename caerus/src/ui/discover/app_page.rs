// SPDX-License-Identifier: GPL-3.0-or-later
//! The page of one app, with its sources and actions.
use super::focus::{focus_button, focus_position, focused_label, focused_position};
use super::{find, refresh_marks, Inner, Shown};
use crate::ui::discover_items::{default_offer, Entry, OfferKey};
use crate::ui::store_parts::heading;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

/// Opens the page of the app that has the offer `app`.
pub(super) fn show_app(inner: &Rc<Inner>, app: &OfferKey, from: &'static str) {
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
pub(super) fn focus_card(inner: &Inner, shown: &Shown) {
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

pub(super) fn fill_app_page(inner: &Rc<Inner>) {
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
