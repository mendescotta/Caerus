// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of the sidebar's lists.
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;

/// A row with an icon and one line of text, and its label.
pub(super) fn icon_row(
    icon: &str,
    text: &str,
    ellipsize: EllipsizeMode,
) -> (gtk::ListBoxRow, gtk::Label) {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.set_margin_start(8);
    content.set_margin_end(8);
    content.set_margin_top(5);
    content.set_margin_bottom(5);
    content.append(&gtk::Image::from_icon_name(icon));
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_max_width_chars(24);
    label.set_ellipsize(ellipsize);
    content.append(&label);

    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row.set_tooltip_text(Some(text));
    (row, label)
}

pub(super) fn named_row(icon: &str, name: &str) -> gtk::ListBoxRow {
    let (row, _) = icon_row(icon, name, EllipsizeMode::End);
    row.update_property(&[gtk::accessible::Property::Label(name)]);
    row
}

pub(super) fn sidebar_list(mode: gtk::SelectionMode) -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.set_selection_mode(mode);
    list.add_css_class("navigation-sidebar");
    list
}
