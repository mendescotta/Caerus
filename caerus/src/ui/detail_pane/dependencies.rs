// SPDX-License-Identifier: GPL-3.0-or-later
//! The dependency cards: names that open their package, with a summary shown
//! over them.
use super::cards::{card, counted_heading, scroll};
use super::header::{chip, description, state_text};
use super::Inner;
use crate::backend::package::{pkg_format_size, pkg_state_icon, Package, PackageObject, PkgState};
use crate::backend::package_store::PackageStore;
use crate::ui::dialog_util::set_count;
use gtk::prelude::*;
use std::collections::HashMap;
use std::rc::Rc;

pub(super) struct DependencyCard {
    pub(super) card: gtk::Box,
    pill: gtk::Label,
    list: gtk::ListBox,
    placeholder: gtk::Label,
}

impl DependencyCard {
    pub(super) fn new(title: &str) -> Self {
        let card = card();
        let (heading, pill) = counted_heading(title);
        heading.set_margin_bottom(8);
        card.append(&heading);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_hexpand(true);
        list.set_halign(gtk::Align::Fill);
        let placeholder = gtk::Label::new(Some("Select a package"));
        placeholder.add_css_class("dim-label");
        placeholder.set_margin_top(12);
        list.set_placeholder(Some(&placeholder));
        card.append(&scroll(&list, 180));
        Self {
            card,
            pill,
            list,
            placeholder,
        }
    }

    pub(super) fn show_loading(&self) {
        self.card.set_visible(true);
        self.placeholder.set_text("Loading\u{2026}");
        set_count(&self.pill, None);
        clear(&self.list);
    }

    pub(super) fn show(&self, names: Option<Vec<String>>, store: &PackageStore) {
        let names = names.unwrap_or_default();
        self.card.set_visible(!names.is_empty());
        set_count(&self.pill, (!names.is_empty()).then_some(names.len()));
        clear(&self.list);
        if names.is_empty() {
            return;
        }
        let packages = store.snapshot_objects_for(&names.iter().cloned().collect());
        for name in names {
            self.list.append(&row(&name, &packages));
        }
    }
}

pub(super) fn wire(inner: &Rc<Inner>) {
    for card in [&inner.dependencies, &inner.dependents] {
        let inner = inner.clone();
        card.list.connect_row_activated(move |_, row| {
            // Only rows naming a known package are activatable, and their
            // label is exactly that name.
            if let Some(label) = row.child().and_downcast::<gtk::Label>() {
                for f in inner.on_jump_to_package.borrow().iter() {
                    f(label.text().to_string());
                }
            }
        });
    }
}

pub(super) fn clear(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn row(name: &str, packages: &HashMap<String, PackageObject>) -> gtk::ListBoxRow {
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_margin_start(8);
    label.set_margin_top(4);
    label.set_margin_bottom(4);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&label));

    let package = packages.get(name).map(|object| object.pkg().clone());
    let installed = |p: &Package| p.state != PkgState::NotInstalled;
    label.add_css_class(if package.as_ref().is_some_and(installed) {
        "pkg-installed"
    } else {
        "dim-label"
    });
    if let Some(package) = package {
        row.set_has_tooltip(true);
        row.connect_query_tooltip(move |_, _, _, _, tooltip| {
            tooltip.set_custom(Some(&summary(&package)));
            true
        });
    } else {
        // Not a known package: nothing to jump to.
        row.set_activatable(false);
    }
    row
}

/// What the tooltip of a dependency shows.
fn summary(pkg: &Package) -> gtk::Box {
    let summary = gtk::Box::new(gtk::Orientation::Vertical, 4);
    summary.set_margin_start(10);
    summary.set_margin_end(10);
    summary.set_margin_top(8);
    summary.set_margin_bottom(8);

    let title = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if let Some(icon) = pkg_state_icon(pkg.state, pkg.mark) {
        title.append(&gtk::Image::from_icon_name(icon));
    }
    let name = gtk::Label::new(Some(&pkg.name));
    name.add_css_class("title-3");
    title.append(&name);
    let (state, class) = state_text(pkg.state);
    title.append(&chip(state, class));
    summary.append(&title);

    let line = |text: &str| {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        summary.append(&label);
        label
    };
    if let Some(text) = description(pkg) {
        let label = line(text);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::Word);
        label.set_max_width_chars(40);
        label.add_css_class("dim-label");
    }
    let version = pkg.version_installed.as_ref();
    if let Some(version) = version.or(pkg.version_available.as_ref()) {
        line(version).add_css_class("dim-label");
    }
    if pkg.install_size > 0 {
        line(&format!("Size: {}", pkg_format_size(pkg.install_size)));
    }
    if let Some(repository) = &pkg.repository {
        line(&format!("Source: {repository}"));
    }
    summary
}
