// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of repositories to filter by, and giving them names.
use super::row::{icon_row, sidebar_list};
use crate::backend::repo_names::{display_repo, RepoNames};
use crate::ui::dialog_util::{modal_window, present_focused};
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const ICON: &str = "network-server-symbolic";

type Listeners = RefCell<Vec<Box<dyn Fn(Option<String>)>>>;

pub(super) struct RepositoryList {
    pub(super) list: gtk::ListBox,
    /// Every repository, and whether it is stale: no longer configured, but
    /// packages were installed from it.
    all: RefCell<Vec<(String, bool)>>,
    /// The ones in the list, below "All Repositories".
    shown: RefCell<Vec<String>>,
    show_stale: Cell<bool>,
    names: RefCell<RepoNames>,
    on_changed: Listeners,
}

fn all_row() -> gtk::ListBoxRow {
    icon_row(ICON, "All Repositories", EllipsizeMode::Middle).0
}

impl RepositoryList {
    pub(super) fn new() -> Rc<Self> {
        let list = sidebar_list(gtk::SelectionMode::Single);
        list.append(&all_row());
        let repositories = Rc::new(Self {
            list,
            all: RefCell::default(),
            shown: RefCell::default(),
            show_stale: Cell::new(true),
            names: RefCell::new(RepoNames::load()),
            on_changed: RefCell::default(),
        });
        let weak = Rc::downgrade(&repositories);
        repositories.list.connect_row_selected(move |_, row| {
            let (Some(row), Some(repositories)) = (row, weak.upgrade()) else {
                return;
            };
            let url = match row.index() {
                ..=0 => None,
                index => repositories
                    .shown
                    .borrow()
                    .get((index - 1) as usize)
                    .cloned(),
            };
            for cb in repositories.on_changed.borrow().iter() {
                cb(url.clone());
            }
        });
        repositories.select_all();
        repositories
    }

    pub(super) fn connect_changed(&self, f: impl Fn(Option<String>) + 'static) {
        self.on_changed.borrow_mut().push(Box::new(f));
    }

    pub(super) fn select_all(&self) {
        self.list.select_row(self.list.row_at_index(0).as_ref());
    }

    pub(super) fn set_available(
        self: &Rc<Self>,
        mut urls: Vec<String>,
        configured: &std::collections::HashSet<String>,
    ) {
        urls.sort();
        urls.dedup();
        *self.all.borrow_mut() = urls
            .into_iter()
            .map(|url| {
                let stale = !configured.contains(&url);
                (url, stale)
            })
            .collect();
        self.rebuild();
    }

    pub(super) fn shows_stale(&self) -> bool {
        self.show_stale.get()
    }

    pub(super) fn set_show_stale(self: &Rc<Self>, show: bool) {
        if self.show_stale.replace(show) != show {
            self.rebuild();
        }
    }

    fn rebuild(self: &Rc<Self>) {
        let previously_selected = self
            .list
            .selected_row()
            .map(|r| r.index())
            .filter(|&i| i > 0)
            .and_then(|i| self.shown.borrow().get((i - 1) as usize).cloned());

        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.list.append(&all_row());

        let show_stale = self.show_stale.get();
        let displayed: Vec<(String, bool)> = self
            .all
            .borrow()
            .iter()
            .filter(|(_, stale)| show_stale || !stale)
            .cloned()
            .collect();
        for (url, stale) in &displayed {
            self.list.append(&self.repo_row(url, *stale));
        }
        *self.shown.borrow_mut() = displayed.into_iter().map(|(url, _)| url).collect();

        let restore_index = previously_selected
            .as_ref()
            .and_then(|name| self.shown.borrow().iter().position(|r| r == name))
            .map_or(0, |pos| pos as i32 + 1);

        if let Some(row) = self.list.row_at_index(restore_index) {
            self.list.select_row(Some(&row));
        }
    }

    fn repo_row(self: &Rc<Self>, url: &str, stale: bool) -> gtk::ListBoxRow {
        let (row, label) = icon_row(ICON, &self.display_name(url), EllipsizeMode::Middle);
        if stale {
            label.add_css_class("dim-label");
            row.set_tooltip_text(Some(&format!(
                "{url}\nNot currently configured — packages were installed from it in the past"
            )));
        } else {
            row.set_tooltip_text(Some(url));
        }

        let gesture = gtk::GestureClick::new();
        gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
        let weak = Rc::downgrade(self);
        let url = url.to_string();
        gesture.connect_pressed(move |g, _n_press, _x, _y| {
            let (Some(widget), Some(repositories)) = (g.widget(), weak.upgrade()) else {
                return;
            };
            let root = widget.root().and_downcast::<gtk::Window>();
            repositories.show_rename_dialog(root, url.clone(), &label);
        });
        if let Some(content) = row.child() {
            content.add_controller(gesture);
        }
        row
    }

    fn display_name(&self, url: &str) -> String {
        self.names
            .borrow()
            .get(url)
            .map_or_else(|| display_repo(url).to_string(), str::to_string)
    }

    /// `label` is the one in the row, which shows the new name at once.
    fn show_rename_dialog(
        self: &Rc<Self>,
        parent: Option<gtk::Window>,
        url: String,
        label: &gtk::Label,
    ) {
        let (dlg, outer) = modal_window("Rename Repository", parent.as_ref(), false, (380, -1), 10);

        let url_label = gtk::Label::new(Some(&url));
        url_label.set_xalign(0.0);
        url_label.set_wrap(true);
        url_label.set_selectable(true);
        url_label.add_css_class("dim-label");
        outer.append(&url_label);

        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some(display_repo(&url)));
        if let Some(current) = self.names.borrow().get(&url) {
            entry.set_text(current);
        }
        entry.set_activates_default(true);
        outer.append(&entry);

        let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        btn_box.set_halign(gtk::Align::End);
        btn_box.set_margin_top(4);
        let reset_btn = gtk::Button::with_label("Reset to Default");
        let cancel_btn = gtk::Button::with_label("Cancel");
        let save_btn = gtk::Button::with_label("Save");
        save_btn.add_css_class("suggested-action");
        btn_box.append(&reset_btn);
        btn_box.append(&cancel_btn);
        btn_box.append(&save_btn);
        outer.append(&btn_box);

        dlg.set_default_widget(Some(&save_btn));

        {
            let repositories = self.clone();
            let url = url.clone();
            let label = label.clone();
            let dlg = dlg.clone();
            reset_btn.connect_clicked(move |_| {
                repositories.names.borrow_mut().set(&url, "");
                label.set_text(display_repo(&url));
                dlg.destroy();
            });
        }
        {
            let dlg = dlg.clone();
            cancel_btn.connect_clicked(move |_| dlg.destroy());
        }
        {
            let repositories = self.clone();
            let label = label.clone();
            let entry = entry.clone();
            let dlg = dlg.clone();
            save_btn.connect_clicked(move |_| {
                repositories.names.borrow_mut().set(&url, &entry.text());
                label.set_text(&repositories.display_name(&url));
                dlg.destroy();
            });
        }

        present_focused(&dlg, &entry);
    }
}
