// SPDX-License-Identifier: GPL-3.0-or-later
//! The page of one app.
use super::card::{clear_flow, grid};
use super::icon::{clear_icon_tile, symbolic_or_fallback};
use super::{clear_box, set_chip};
use crate::ui::widgets::link_or_text;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

pub(crate) const PAGE_ICON: i32 = 128;

pub(crate) fn tile(icon: &str, value: &str, caption: &str) -> gtk::Box {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 4);
    tile.add_css_class("info-tile");
    let image = gtk::Image::from_icon_name(symbolic_or_fallback(icon));
    image.set_pixel_size(20);
    tile.append(&image);
    let value_label = gtk::Label::new(Some(value));
    value_label.add_css_class("heading");
    value_label.set_wrap(true);
    value_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    value_label.set_justify(gtk::Justification::Center);
    value_label.set_max_width_chars(18);
    value_label.set_selectable(true);
    tile.append(&value_label);
    let caption_label = gtk::Label::new(Some(caption));
    caption_label.add_css_class("caption");
    caption_label.add_css_class("dim-label");
    tile.append(&caption_label);
    tile
}

/// The page of one app. A source fills it in and adds its own buttons.
pub(crate) struct AppPage {
    pub(crate) icon: gtk::Image,
    pub(crate) name: gtk::Label,
    pub(crate) developer: gtk::Label,
    pub(crate) chip: gtk::Label,
    pub(crate) note: gtk::Label,
    pub(crate) progress: gtk::ProgressBar,
    /// "Get it from": the sources of this app. Whoever fills it shows it, and
    /// only for two or more.
    pub(crate) offers: gtk::Box,
    /// The chosen source's buttons.
    pub(crate) actions: gtk::Box,
    pub(crate) summary: gtk::Label,
    pub(crate) description: gtk::Label,
    pub(crate) tiles: gtk::FlowBox,
    pub(crate) links: gtk::FlowBox,
    /// Goes up when the page is cleared: work that follows an app compares it
    /// to know the page still shows that app.
    pub(crate) fills: Rc<Cell<u32>>,
}

impl AppPage {
    /// Appends the page's parts to `content`.
    pub(super) fn new(content: &gtk::Box) -> Self {
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        let icon = gtk::Image::new();
        icon.set_valign(gtk::Align::Center);
        hero.append(&icon);
        let identity = gtk::Box::new(gtk::Orientation::Vertical, 4);
        identity.set_hexpand(true);
        identity.set_valign(gtk::Align::Center);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_wrap(true);
        name.add_css_class("title-1");
        identity.append(&name);
        let developer = gtk::Label::new(None);
        developer.set_xalign(0.0);
        developer.set_selectable(true);
        developer.add_css_class("dim-label");
        identity.append(&developer);
        let chip = gtk::Label::new(None);
        chip.add_css_class("chip");
        chip.set_halign(gtk::Align::Start);
        chip.set_margin_top(4);
        identity.append(&chip);
        let note = gtk::Label::new(None);
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.add_css_class("caption");
        identity.append(&note);
        let progress = gtk::ProgressBar::new();
        identity.append(&progress);
        hero.append(&identity);
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
        actions.set_valign(gtk::Align::Center);
        hero.append(&actions);
        content.append(&hero);
        let offers = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&offers);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.add_css_class("title-3");
        content.append(&summary);
        let description = gtk::Label::new(None);
        description.set_xalign(0.0);
        description.set_wrap(true);
        description.set_selectable(true);
        content.append(&description);
        let tiles = grid(4);
        tiles.set_margin_top(6);
        content.append(&tiles);
        let links = gtk::FlowBox::new();
        links.set_selection_mode(gtk::SelectionMode::None);
        links.set_homogeneous(false);
        links.set_halign(gtk::Align::Start);
        links.set_max_children_per_line(9);
        content.append(&links);
        let page = Self {
            icon,
            name,
            developer,
            chip,
            note,
            progress,
            offers,
            actions,
            summary,
            description,
            tiles,
            links,
            fills: Rc::default(),
        };
        page.clear();
        page
    }

    /// Back to an empty page, so nothing of the last app or source stays.
    pub(crate) fn clear(&self) {
        self.fills.set(self.fills.get().wrapping_add(1));
        clear_icon_tile(&self.icon, PAGE_ICON);
        self.icon.set_icon_name(None);
        for label in [
            &self.name,
            &self.developer,
            &self.summary,
            &self.description,
        ] {
            label.set_text("");
        }
        // A source without a long text hides this one.
        self.description.set_visible(true);
        self.set_chip(None);
        self.set_note("", false);
        self.progress.set_visible(false);
        self.progress.set_fraction(0.0);
        clear_box(&self.offers);
        self.offers.set_visible(false);
        clear_box(&self.actions);
        clear_flow(&self.tiles);
        self.set_links(&[]);
    }

    /// Text and CSS class; `None` hides the chip.
    pub(crate) fn set_chip(&self, chip: Option<(&str, &str)>) {
        set_chip(&self.chip, chip);
    }

    /// The line under the chip; an empty one is hidden.
    pub(crate) fn set_note(&self, text: &str, error: bool) {
        self.note.set_text(text);
        self.note.set_visible(!text.is_empty());
        if error {
            self.note.add_css_class("error");
        } else {
            self.note.remove_css_class("error");
        }
    }

    /// Adds a button under the ones already there. The page owns `run`, which
    /// must hold the view weakly.
    pub(crate) fn add_action(
        &self,
        label: &str,
        class: Option<&str>,
        run: impl Fn(&gtk::Button) + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        if let Some(class) = class {
            button.add_css_class(class);
        }
        button.connect_clicked(run);
        self.actions.append(&button);
        button
    }

    /// Replaces the links, each a URL and its label; without any, their row
    /// is hidden.
    pub(crate) fn set_links(&self, links: &[(&str, &str)]) {
        clear_flow(&self.links);
        for (url, label) in links {
            self.links.insert(&link_or_text(url, label), -1);
        }
        self.links.set_visible(!links.is_empty());
    }
}
