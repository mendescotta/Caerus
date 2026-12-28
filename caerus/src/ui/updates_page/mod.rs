// SPDX-License-Identifier: GPL-3.0-or-later
//! The Updates page: per-package selection, sizes, a download total and
//! loading / empty / error states.
//!
//! Layout and state model adapted from Shelly's update page
//! (`ui/update_page.ui`, `pages/update_page.zig`, Seafoam-Labs/Shelly-ALPM,
//! GPL-3.0). Its source chips become state chips here (Available, Held back)
//! because Caerus has a single package source per system.
//!
//! The page never starts a transaction itself: it reports an
//! `UpgradeRequest` and `window` routes it through the existing flows
//! (the full system upgrade, or marks plus the pending-changes review).

#[cfg(test)]
mod probe;
mod render;
mod row;
mod summary;
#[cfg(test)]
mod tests;

use crate::backend::package::{Package, PackageObject, PkgState};
use crate::ui::widgets::{EmptyState, PageHeader};
use gio::prelude::*;
use gtk::prelude::*;
#[cfg(test)]
pub(crate) use probe::smoke_test_rows;
use row::{build_row, package_of, parts, IconCache};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use summary::is_available;

pub(crate) type OpenPackage = Rc<RefCell<Option<Box<dyn Fn(&str)>>>>;

/// What the user asked the Updates page to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpgradeRequest {
    /// Every available update is included: the existing full system upgrade.
    All,
    /// A subset: mark these packages and use the pending-changes review.
    Selected(Vec<String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Chip {
    Available,
    Held,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Freshness {
    NotRefreshed,
    Failed,
    Ok,
}

type UpgradeCallback = Rc<RefCell<Option<Box<dyn Fn(UpgradeRequest)>>>>;

struct Inner {
    root: gtk::Box,
    header: PageHeader,
    chip_available: gtk::ToggleButton,
    chip_held: gtk::ToggleButton,
    refresh: gtk::Button,
    state: gtk::Stack,
    empty: EmptyState,
    error: EmptyState,
    card_title: gtk::Label,
    card_sub: gtk::Label,
    action_bar: gtk::Box,
    action_note: gtk::Label,
    upgrade: gtk::Button,
    store: gio::ListStore,
    filter: gtk::CustomFilter,
    chip: Rc<Cell<Chip>>,
    excluded: RefCell<HashSet<String>>,
    open: OpenPackage,
    on_upgrade: UpgradeCallback,
    freshness: Cell<Freshness>,
    last_sync: RefCell<Option<String>>,
    loading: Cell<bool>,
    has_data: Cell<bool>,
    icons: IconCache,
}

#[derive(Clone)]
pub(crate) struct UpdatesPage {
    inner: Rc<Inner>,
}

impl UpdatesPage {
    pub(crate) fn new(open: OpenPackage) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.add_css_class("page-body");
        let header = PageHeader::new("Updates", "");
        root.append(header.widget());

        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let chip_available = gtk::ToggleButton::with_label("Available");
        let chip_held = gtk::ToggleButton::with_label("Held back");
        chip_held.set_group(Some(&chip_available));
        chip_available.set_active(true);
        for chip in [&chip_available, &chip_held] {
            chips.append(chip);
        }
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        chips.append(&spacer);
        let refresh = gtk::Button::with_label("Check again");
        let refresh_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        refresh_content.append(&gtk::Image::from_icon_name("view-refresh-symbolic"));
        refresh_content.append(&gtk::Label::new(Some("Check again")));
        refresh.set_child(Some(&refresh_content));
        refresh.update_property(&[gtk::accessible::Property::Label("Check for updates")]);
        chips.append(&refresh);
        root.append(&chips);

        let store = gio::ListStore::new::<PackageObject>();
        let chip_cell = Rc::new(Cell::new(Chip::Available));
        let filter = {
            let chip = chip_cell.clone();
            gtk::CustomFilter::new(move |object| {
                let Some(object) = object.downcast_ref::<PackageObject>() else {
                    return false;
                };
                let held = object.pkg().is_held_back();
                match chip.get() {
                    Chip::Available => !held,
                    Chip::Held => held,
                }
            })
        };
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let selection = gtk::NoSelection::new(Some(filtered.clone()));
        let list = gtk::ListView::new(Some(selection.clone()), None::<gtk::ListItemFactory>);
        list.set_single_click_activate(true);
        list.set_show_separators(true);
        list.update_property(&[gtk::accessible::Property::Label("Available updates")]);

        let state = gtk::Stack::new();
        state.set_vexpand(true);
        state.set_hhomogeneous(false);
        state.set_vhomogeneous(false);

        let loading_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        loading_box.set_valign(gtk::Align::Center);
        loading_box.set_halign(gtk::Align::Center);
        let spinner = gtk::Spinner::new();
        spinner.set_spinning(true);
        spinner.set_size_request(32, 32);
        loading_box.append(&spinner);
        let loading_label = gtk::Label::new(Some("Checking for updates…"));
        loading_label.add_css_class("title-3");
        loading_box.append(&loading_label);
        state.add_named(&loading_box, Some("loading"));

        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("updates-card");
        card.add_css_class("card");
        let card_title = gtk::Label::new(Some("Available updates"));
        card_title.set_xalign(0.0);
        card_title.add_css_class("heading");
        card_title.add_css_class("updates-card-title");
        let card_sub = gtk::Label::new(None);
        card_sub.set_xalign(0.0);
        card_sub.add_css_class("dim-label");
        card_sub.add_css_class("updates-card-sub");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&list));
        card.append(&card_title);
        card.append(&card_sub);
        card.append(&scroller);
        state.add_named(&card, Some("list"));

        let empty = EmptyState::new("object-select-symbolic", "Your system is up to date", "");
        state.add_named(empty.widget(), Some("empty"));
        let error = EmptyState::new("dialog-warning-symbolic", "Could not load packages", "");
        let retry = gtk::Button::with_label("Try again");
        retry.set_halign(gtk::Align::Center);
        error.add_action(&retry);
        state.add_named(error.widget(), Some("error"));
        state.set_visible_child_name("loading");
        root.append(&state);

        let action_bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        action_bar.add_css_class("action-bar");
        action_bar.add_css_class("card");
        let action_note = gtk::Label::new(Some("Upgrading asks for administrator authorization."));
        action_note.set_xalign(0.0);
        action_note.set_hexpand(true);
        action_note.set_wrap(true);
        action_note.add_css_class("dim-label");
        let upgrade = gtk::Button::with_label("Upgrade all");
        upgrade.add_css_class("suggested-action");
        upgrade.set_sensitive(false);
        action_bar.append(&action_note);
        action_bar.append(&upgrade);
        action_bar.set_visible(false);
        root.append(&action_bar);

        let inner = Rc::new(Inner {
            root,
            header,
            chip_available,
            chip_held,
            refresh,
            state,
            empty,
            error,
            card_title,
            card_sub,
            action_bar,
            action_note,
            upgrade,
            store,
            filter,
            chip: chip_cell,
            excluded: RefCell::new(HashSet::new()),
            open,
            on_upgrade: Rc::new(RefCell::new(None)),
            freshness: Cell::new(Freshness::NotRefreshed),
            last_sync: RefCell::new(None),
            loading: Cell::new(false),
            has_data: Cell::new(false),
            icons: RefCell::new(HashMap::new()),
        });
        let page = Self { inner };
        page.wire(&list, &retry);
        page.render();
        page
    }

    fn wire(&self, list: &gtk::ListView, retry: &gtk::Button) {
        let inner = &self.inner;

        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&build_row()));
            }
        });
        {
            let page = Rc::downgrade(inner);
            factory.connect_bind(move |_, item| {
                let (Some(inner), Some(item)) =
                    (page.upgrade(), item.downcast_ref::<gtk::ListItem>())
                else {
                    return;
                };
                Self { inner }.bind_row(item);
            });
        }
        {
            // Wire the per-row widgets once; handlers read the bound item fresh
            // because list items are recycled.
            let page = Rc::downgrade(inner);
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(row) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let Some(row_parts) = parts(&row) else {
                    return;
                };
                let weak_item = item.downgrade();
                {
                    let page = page.clone();
                    let weak_item = weak_item.clone();
                    row_parts.check.connect_toggled(move |check| {
                        let (Some(inner), Some(item)) = (page.upgrade(), weak_item.upgrade())
                        else {
                            return;
                        };
                        let Some(pkg) = package_of(&item) else {
                            return;
                        };
                        let included = check.is_active();
                        let changed = {
                            let mut excluded = inner.excluded.borrow_mut();
                            if included {
                                excluded.remove(&pkg.name)
                            } else {
                                excluded.insert(pkg.name)
                            }
                        };
                        if changed {
                            Self { inner }.render();
                        }
                    });
                }
                {
                    let page = page.clone();
                    row_parts.upgrade.connect_clicked(move |_| {
                        let (Some(inner), Some(item)) = (page.upgrade(), weak_item.upgrade())
                        else {
                            return;
                        };
                        if let Some(pkg) = package_of(&item) {
                            Self { inner }.request(UpgradeRequest::Selected(vec![pkg.name]));
                        }
                    });
                }
            });
        }
        list.set_factory(Some(&factory));
        {
            let page = Rc::downgrade(inner);
            list.connect_activate(move |list, position| {
                let Some(inner) = page.upgrade() else {
                    return;
                };
                let name = list
                    .model()
                    .and_then(|model| model.item(position))
                    .and_downcast::<PackageObject>()
                    .map(|object| object.name());
                let open = inner.open.borrow();
                if let (Some(name), Some(callback)) = (name, open.as_ref()) {
                    callback(&name);
                }
            });
        }

        for (button, chip) in [
            (&inner.chip_available, Chip::Available),
            (&inner.chip_held, Chip::Held),
        ] {
            let page = Rc::downgrade(inner);
            button.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                let Some(inner) = page.upgrade() else {
                    return;
                };
                inner.chip.set(chip);
                inner.filter.changed(gtk::FilterChange::Different);
                Self { inner }.render();
            });
        }
        {
            let page = Rc::downgrade(inner);
            inner.upgrade.connect_clicked(move |_| {
                if let Some(inner) = page.upgrade() {
                    let page = Self { inner };
                    page.request(page.upgrade_request());
                }
            });
        }
        {
            let refresh = inner.refresh.clone();
            retry.connect_clicked(move |_| refresh.emit_clicked());
        }
    }

    fn request(&self, request: UpgradeRequest) {
        if self.inner.loading.get() || !self.inner.has_data.get() {
            return;
        }
        if let Some(callback) = self.inner.on_upgrade.borrow().as_ref() {
            callback(request);
        }
    }

    /// The packages offered by the repositories. Held back ones are listed
    /// but never included.
    pub(crate) fn set_packages(&self, packages: &[Package]) {
        let mut names = HashSet::new();
        let items: Vec<PackageObject> = packages
            .iter()
            .filter(|p| p.state == PkgState::Upgradable || p.is_held_back())
            .map(|p| {
                if is_available(p) {
                    names.insert(p.name.clone());
                }
                PackageObject::new(p.clone())
            })
            .collect();
        self.inner
            .store
            .splice(0, self.inner.store.n_items(), &items);
        self.inner
            .excluded
            .borrow_mut()
            .retain(|name| names.contains(name));
        self.inner.has_data.set(true);
        self.inner.loading.set(false);
        self.render();
    }

    pub(crate) fn set_loading(&self, loading: bool) {
        self.inner.loading.set(loading);
        self.inner.refresh.set_sensitive(!loading);
        self.render();
    }

    pub(crate) fn show_error(&self, message: &str) {
        self.inner.loading.set(false);
        self.inner.has_data.set(false);
        self.inner.error.set(
            "dialog-warning-symbolic",
            "Could not load packages",
            &format!("{message}\nUse Check again to retry."),
        );
        self.inner.state.set_visible_child_name("error");
        self.inner.action_bar.set_visible(false);
        self.inner.upgrade.set_sensitive(false);
        self.inner.header.set_subtitle(&self.freshness_text());
    }

    pub(crate) fn sync_finished(&self, success: bool) {
        if success {
            self.inner.freshness.set(Freshness::Ok);
            *self.inner.last_sync.borrow_mut() = glib::DateTime::now_local()
                .ok()
                .and_then(|d| d.format("%H:%M").ok())
                .map(|s| s.to_string());
        } else {
            self.inner.freshness.set(Freshness::Failed);
        }
        self.render();
    }

    // ---- wiring for Workflows -------------------------------------------

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.inner.root
    }

    pub(crate) fn refresh_button(&self) -> gtk::Button {
        self.inner.refresh.clone()
    }

    pub(crate) fn available_count(&self) -> usize {
        self.counts().0
    }

    pub(crate) fn connect_upgrade(&self, callback: impl Fn(UpgradeRequest) + 'static) {
        *self.inner.on_upgrade.borrow_mut() = Some(Box::new(callback));
    }
}
