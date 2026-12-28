// SPDX-License-Identifier: GPL-3.0-or-later
//! The card listing a package's files, read only once it is opened.
use super::cards::{card, counted_heading, scroll};
use super::dependencies::clear;
use super::Inner;
use crate::ui::dialog_util::set_count;
use gtk::prelude::*;
use std::rc::Rc;

const MAX_SHOWN: usize = 300;

pub(super) struct FilesCard {
    pub(super) card: gtk::Box,
    pill: gtk::Label,
    expander: gtk::Expander,
    list: gtk::ListBox,
}

impl FilesCard {
    pub(super) fn new() -> Self {
        let card = card();
        let (heading, pill) = counted_heading("Files");
        let expander = gtk::Expander::new(None);
        expander.set_label_widget(Some(&heading));
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        expander.set_child(Some(&scroll(&list, 260)));
        expander.set_margin_top(4);
        card.append(&expander);
        Self {
            card,
            pill,
            expander,
            list,
        }
    }

    /// Closed and empty again, for another package.
    pub(super) fn reset(&self) {
        self.expander.set_expanded(false);
        self.show(None);
    }

    fn show(&self, files: Option<Vec<String>>) {
        clear(&self.list);
        set_count(&self.pill, files.as_ref().map(Vec::len));
        let Some(mut files) = files else { return };
        files.sort();
        for file in files.iter().take(MAX_SHOWN) {
            let label = gtk::Label::new(Some(file));
            label.set_selectable(true);
            label.add_css_class("monospace");
            self.add_row(&label, 2);
        }
        if files.len() > MAX_SHOWN {
            let more = files.len() - MAX_SHOWN;
            let label = gtk::Label::new(Some(&format!("\u{2026} and {more} more")));
            label.add_css_class("dim-label");
            let row = self.add_row(&label, 4);
            row.set_activatable(false);
            row.set_selectable(false);
        }
    }

    fn add_row(&self, label: &gtk::Label, margin: i32) -> gtk::ListBoxRow {
        label.set_xalign(0.0);
        label.set_margin_start(8);
        label.set_margin_top(margin);
        label.set_margin_bottom(margin);
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(label));
        self.list.append(&row);
        row
    }
}

pub(super) fn wire(inner: &Rc<Inner>) {
    let expander = inner.files.expander.clone();
    let inner = inner.clone();
    expander.connect_expanded_notify(move |expander| {
        if !expander.is_expanded() {
            return;
        }
        let Some(name) = inner.current_pkgname.borrow().clone() else {
            return;
        };
        let generation = inner.selection_generation.get();
        let pane = inner.clone();
        inner.store.get_files_async(&name, move |files| {
            if pane.is_current(generation) {
                pane.files.show(files);
            }
        });
    });
}
