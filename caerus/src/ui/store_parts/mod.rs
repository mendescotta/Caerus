// SPDX-License-Identifier: GPL-3.0-or-later
//! The widgets every store view is made of: app cards and their grids,
//! category tiles, the app page, and moving between a store's pages.

mod app_page;
mod card;
mod icon;
mod layout;
mod pages;
#[cfg(test)]
mod tests;

pub(crate) use app_page::{tile, AppPage, PAGE_ICON};
pub(crate) use card::{
    card_button, card_grid, category_tile, clear_flow, grid, set_store_columns, AppCard,
};
use gtk::prelude::*;
pub(crate) use icon::{clear_icon_tile, set_icon_tile};
pub(crate) use layout::{clamped, heading};
pub(crate) use pages::StorePages;

/// Icon size of an app card; the app page has `PAGE_ICON`.
pub(super) const CARD_ICON: i32 = 56;

/// A line above the pages telling what a source is doing or what failed;
/// hidden while there is nothing to tell.
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub(super) struct StatusLine {
    pub(super) root: gtk::Box,
    label: gtk::Label,
    retry: gtk::Button,
}

#[cfg(any(feature = "flatpak", feature = "appimage"))]
impl StatusLine {
    pub(super) fn new(retry: impl Fn() + 'static) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        root.set_visible(false);
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_selectable(true);
        label.set_hexpand(true);
        root.append(&label);
        let button = gtk::Button::with_label("Retry");
        button.set_valign(gtk::Align::Center);
        button.connect_clicked(move |_| retry());
        root.append(&button);
        Self {
            root,
            label,
            retry: button,
        }
    }

    pub(super) fn show(&self, text: Option<String>, error: bool, retry: bool) {
        self.root.set_visible(text.is_some());
        self.label.set_text(&text.unwrap_or_default());
        if error {
            self.label.add_css_class("error");
        } else {
            self.label.remove_css_class("error");
        }
        self.retry.set_visible(retry);
    }
}

fn drop_classes(widget: &impl IsA<gtk::Widget>, prefix: &str) {
    for class in widget.css_classes() {
        if class.starts_with(prefix) {
            widget.remove_css_class(&class);
        }
    }
}

fn set_chip(label: &gtk::Label, chip: Option<(&str, &str)>) {
    drop_classes(label, "chip-");
    if let Some((text, class)) = chip {
        label.set_text(text);
        label.add_css_class(class);
    }
    label.set_visible(chip.is_some());
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}
