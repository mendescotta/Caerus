// SPDX-License-Identifier: GPL-3.0-or-later
//! The card of one app, and the grids and tiles of the store pages.
use super::icon::symbolic_or_fallback;
use super::{clear_box, set_chip, CARD_ICON};
use gtk::prelude::*;
use gtk::{gio, glib};

/// An app card, as every store view shows them;
/// its parts are found again from its root when a grid rebinds it.
pub(crate) struct AppCard {
    pub(crate) root: gtk::Box,
    pub(crate) icon: gtk::Image,
    pub(crate) name: gtk::Label,
    pub(crate) developer: gtk::Label,
    pub(crate) summary: gtk::Label,
    pub(crate) chip: gtk::Label,
    /// Where the app comes from, one small label per source.
    pub(crate) tags: gtk::Box,
}

impl AppCard {
    pub(crate) fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        root.add_css_class("app-card");
        root.set_hexpand(true);
        let icon = gtk::Image::new();
        icon.set_pixel_size(CARD_ICON);
        icon.set_valign(gtk::Align::Center);
        root.append(&icon);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        // Grids fit as many cards per line as their natural width allows;
        // a long name or summary must not cost the grid a column.
        name.set_max_width_chars(22);
        name.add_css_class("heading");
        text.append(&name);
        let developer = gtk::Label::new(None);
        developer.set_xalign(0.0);
        developer.set_ellipsize(gtk::pango::EllipsizeMode::End);
        developer.set_max_width_chars(26);
        developer.add_css_class("caption");
        developer.add_css_class("dim-label");
        text.append(&developer);
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.set_lines(2);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
        summary.set_max_width_chars(24);
        summary.set_margin_top(2);
        text.append(&summary);
        let chip = gtk::Label::new(Some("Installed"));
        chip.add_css_class("chip");
        chip.add_css_class("chip-ok");
        chip.set_halign(gtk::Align::Start);
        chip.set_margin_top(4);
        text.append(&chip);
        let tags = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tags.set_margin_top(4);
        tags.set_visible(false);
        text.append(&tags);
        root.append(&text);
        AppCard {
            root,
            icon,
            name,
            developer,
            summary,
            chip,
            tags,
        }
    }

    pub(crate) fn find(root: &gtk::Box) -> Option<Self> {
        let icon = root.first_child().and_downcast::<gtk::Image>()?;
        let text = icon.next_sibling().and_downcast::<gtk::Box>()?;
        let name = text.first_child().and_downcast::<gtk::Label>()?;
        let developer = name.next_sibling().and_downcast::<gtk::Label>()?;
        let summary = developer.next_sibling().and_downcast::<gtk::Label>()?;
        let chip = summary.next_sibling().and_downcast::<gtk::Label>()?;
        let tags = chip.next_sibling().and_downcast::<gtk::Box>()?;
        Some(AppCard {
            root: root.clone(),
            icon,
            name,
            developer,
            summary,
            chip,
            tags,
        })
    }

    /// Text and CSS class; `None` hides the chip.
    pub(crate) fn set_chip(&self, chip: Option<(&str, &str)>) {
        set_chip(&self.chip, chip);
    }

    /// Replaces the tags; without any, their row takes no space.
    pub(crate) fn set_tags(&self, tags: &[&str]) {
        clear_box(&self.tags);
        for tag in tags {
            let label = gtk::Label::new(Some(tag));
            label.add_css_class("chip");
            self.tags.append(&label);
        }
        self.tags.set_visible(!tags.is_empty());
    }
}

pub(crate) fn grid(columns: u32) -> gtk::FlowBox {
    let grid = gtk::FlowBox::new();
    grid.set_selection_mode(gtk::SelectionMode::None);
    grid.set_homogeneous(true);
    grid.set_min_children_per_line(1);
    grid.set_max_children_per_line(columns);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    grid.set_valign(gtk::Align::Start);
    grid
}

pub(crate) fn clear_flow(flow: &gtk::FlowBox) {
    while let Some(child) = flow.first_child() {
        flow.remove(&child);
    }
}

/// Columns of app cards, category tiles and an app page's info tiles, by window width.
pub(crate) fn set_store_columns(
    narrow: bool,
    cards: &[&gtk::FlowBox],
    categories: &gtk::FlowBox,
    tiles: &gtk::FlowBox,
) {
    let fix = |flow: &gtk::FlowBox, columns: u32| {
        flow.set_min_children_per_line(columns);
        flow.set_max_children_per_line(columns);
    };
    for flow in cards {
        fix(flow, if narrow { 1 } else { 3 });
    }
    fix(categories, if narrow { 2 } else { 3 });
    fix(tiles, if narrow { 2 } else { 4 });
}

/// A virtualized card grid over `model`; activating a card opens its item.
/// Cards are reused, so `fill` must set every part it ever changes. The grid
/// owns both closures: they must hold the view it belongs to weakly.
pub(crate) fn card_grid(
    model: &impl IsA<gio::ListModel>,
    fill: impl Fn(&AppCard, &glib::Object) + 'static,
    open: impl Fn(&glib::Object) + 'static,
) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&AppCard::new().root));
        }
    });
    factory.connect_bind(move |_, item| {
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
            fill(&card, &obj);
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
    view.connect_activate(move |view, position| {
        if let Some(obj) = view.model().and_then(|model| model.item(position)) {
            open(&obj);
        }
    });
    view
}

/// A card as a button, for the small sections of an Explore page.
pub(crate) fn card_button(
    name: &str,
    fill: impl FnOnce(&AppCard),
    open: impl Fn() + 'static,
) -> gtk::Button {
    let card = AppCard::new();
    fill(&card);
    // The button is the card here; two backgrounds would add up.
    card.root.remove_css_class("app-card");
    let button = gtk::Button::new();
    button.set_child(Some(&card.root));
    button.add_css_class("app-card");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button.connect_clicked(move |_| open());
    button
}

pub(crate) fn category_tile(name: &str, symbol: &str, open: impl Fn() + 'static) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(symbolic_or_fallback(symbol));
    icon.set_pixel_size(24);
    content.append(&icon);
    let label = gtk::Label::new(Some(name));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    content.append(&label);
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("category-tile");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button.connect_clicked(move |_| open());
    button
}
