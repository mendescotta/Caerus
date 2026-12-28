// SPDX-License-Identifier: GPL-3.0-or-later
//! The cards of the details pane: their frame, and those that list facts about
//! the package.
use super::Inner;
use crate::backend::package::{pkg_format_size, source_rows, PackageExtraInfo};
use crate::backend::repo_names::{display_repo, RepoNames};
use crate::ui::dialog_util::count_pill;
use crate::ui::widgets::{display_escape, web_url};
use gtk::prelude::*;

pub(super) fn card() -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("card");
    card.set_hexpand(true);
    card.set_halign(gtk::Align::Fill);
    card.set_valign(gtk::Align::Start);
    card.set_size_request(230, -1);
    card
}

fn heading(title: &str) -> gtk::Label {
    let heading = gtk::Label::new(Some(title));
    heading.set_xalign(0.0);
    heading.add_css_class("heading");
    heading
}

fn card_titled(title: &str) -> gtk::Box {
    let card = card();
    let heading = heading(title);
    heading.set_margin_bottom(8);
    card.append(&heading);
    card
}

/// A heading with a count at its end.
pub(super) fn counted_heading(title: &str) -> (gtk::Box, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let heading = heading(title);
    heading.set_hexpand(true);
    let pill = count_pill();
    row.append(&heading);
    row.append(&pill);
    (row, pill)
}

/// `child` at its own height, scrolling beyond `max_height`.
pub(super) fn scroll(child: &impl IsA<gtk::Widget>, max_height: i32) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_max_content_height(max_height);
    scroll.set_propagate_natural_height(true);
    scroll.set_hexpand(true);
    scroll.set_halign(gtk::Align::Fill);
    scroll.set_child(Some(child));
    scroll
}

pub(super) fn clear(parent: &gtk::Box) {
    while let Some(child) = parent.first_child() {
        parent.remove(&child);
    }
}

pub(super) fn clear_list(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

pub(super) enum Value {
    Text(String),
    Link(String),
}

/// A card of names and values; hidden while it has none.
pub(super) struct FactsCard {
    pub(super) card: gtk::Box,
    rows: gtk::Box,
}

impl FactsCard {
    pub(super) fn new(title: &str) -> Self {
        let card = card_titled(title);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.append(&rows);
        Self { card, rows }
    }

    pub(super) fn show(&self, facts: Vec<(&str, Value)>) {
        clear(&self.rows);
        self.card.set_visible(!facts.is_empty());
        for (name, value) in facts {
            self.rows.append(&fact_row(name, value));
        }
    }
}

fn fact_row(name: &str, value: Value) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let label = gtk::Label::new(Some(name));
    label.set_width_chars(12);
    label.set_xalign(0.0);
    label.set_yalign(0.0);
    label.add_css_class("dim-label");
    row.append(&label);
    match value {
        Value::Text(text) => {
            let value = gtk::Label::new(Some(&text));
            value.set_xalign(0.0);
            value.set_selectable(true);
            value.set_wrap(true);
            value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            value.set_hexpand(true);
            row.append(&value);
        }
        Value::Link(url) => {
            let link = gtk::LinkButton::new(&url);
            link.add_css_class("flat");
            link.add_css_class("inline-link");
            link.set_halign(gtk::Align::Start);
            link.set_hexpand(true);
            if let Some(label) = link.child().and_downcast::<gtk::Label>() {
                label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                label.set_max_width_chars(20);
            }
            row.append(&link);
        }
    }
    row
}

pub(super) fn size_facts(
    inner: &Inner,
    extra: Option<&PackageExtraInfo>,
) -> Vec<(&'static str, Value)> {
    let mut facts = Vec::new();
    let mut add = |name, text: String| facts.push((name, Value::Text(text)));
    if let Some(root) = extra.and_then(|e| e.apk_world_root) {
        let reason = if root {
            "World root — explicitly requested"
        } else {
            "Dependency — another world constraint may keep this installed"
        };
        add("Install reason", reason.into());
    }
    for (name, size) in [
        ("Installed size", inner.install_size.get()),
        ("Download size", inner.download_size.get()),
    ] {
        if size > 0 {
            add(name, pkg_format_size(size));
        }
    }
    if let Some(date) = known(extra.and_then(|e| e.install_date.as_deref())) {
        add("Installed on", date.to_string());
    }
    if let Some(e) = extra.filter(|e| e.has_automatic_install) {
        let automatic = if e.automatic_install { "Yes" } else { "No" };
        add("Auto-installed", automatic.into());
    }
    facts
}

pub(super) fn source_facts(
    inner: &Inner,
    extra: Option<&PackageExtraInfo>,
) -> Vec<(&'static str, Value)> {
    let mut facts = Vec::new();
    if let Some(extra) = extra {
        let names = RepoNames::load();
        let display = |url: &str| names.get(url).unwrap_or(display_repo(url)).to_string();
        for (name, text) in source_rows(extra, display) {
            facts.push((name, Value::Text(text)));
        }
    }
    if let Some(license) = known(extra.and_then(|e| e.license.as_deref())) {
        facts.push(("License", Value::Text(license.to_string())));
    }
    if let Some(maintainer) = known(Some(&inner.current_maintainer.borrow())) {
        facts.push(("Maintainer", Value::Text(maintainer.to_string())));
    }
    if let Some(url) = known(extra.and_then(|e| e.homepage.as_deref())) {
        let value = if web_url(url).is_some() {
            Value::Link(url.to_string())
        } else {
            Value::Text(display_escape(url))
        };
        facts.push(("Homepage", value));
    }
    facts
}

fn known(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

/// What a package provides, requires, conflicts with and replaces.
pub(super) struct RelationsCard {
    pub(super) card: gtk::Box,
    groups: gtk::Box,
}

impl RelationsCard {
    pub(super) fn new() -> Self {
        let card = card_titled("Provides & Requires");
        let groups = gtk::Box::new(gtk::Orientation::Vertical, 12);
        card.append(&scroll(&groups, 220));
        Self { card, groups }
    }

    pub(super) fn show(&self, extra: Option<&PackageExtraInfo>) {
        clear(&self.groups);
        if let Some(extra) = extra {
            for (title, items, conflict) in [
                ("Provides", &extra.provides, false),
                ("Requires", &extra.shlib_requires, false),
                ("Exports", &extra.shlib_provides, false),
                ("Conflicts", &extra.conflicts, true),
                ("Replaces", &extra.replaces, false),
            ] {
                if !items.is_empty() {
                    self.groups.append(&relation_group(title, items, conflict));
                }
            }
        }
        self.card.set_visible(self.groups.first_child().is_some());
    }
}

fn relation_group(title: &str, items: &[String], conflict: bool) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.add_css_class("dim-label");
    label.set_hexpand(true);
    let count = gtk::Label::new(Some(&items.len().to_string()));
    count.add_css_class("dim-label");
    title_row.append(&label);
    title_row.append(&count);
    group.append(&title_row);

    let flow = gtk::FlowBox::new();
    flow.add_css_class("chip-flow");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_row_spacing(6);
    flow.set_column_spacing(6);
    flow.set_max_children_per_line(64);
    for item in items {
        let tag = gtk::Label::new(Some(item));
        tag.add_css_class("plain-tag");
        if conflict {
            tag.add_css_class("plain-tag-conflict");
        }
        flow.insert(&tag, -1);
    }
    group.append(&flow);
    group
}
