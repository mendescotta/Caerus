// SPDX-License-Identifier: GPL-3.0-or-later
//! The pane that describes the selected package and offers what can be done
//! with it.
mod actions;
mod cards;
mod dependencies;
mod files;
mod header;

use crate::backend::package::{Package, PackageExtraInfo, PkgState};
use crate::backend::package_store::PackageStore;
use actions::Actions;
use cards::{FactsCard, RelationsCard};
use dependencies::DependencyCard;
use files::FilesCard;
use gtk::prelude::*;
use header::Header;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type MarkChangedCbs = RefCell<Vec<Box<dyn Fn()>>>;
type HoldRequestedCbs = RefCell<Vec<Box<dyn Fn(String, bool)>>>;
type ActionRequestedCbs = RefCell<Vec<Box<dyn Fn(String)>>>;

struct Inner {
    widget: gtk::Box,
    store: PackageStore,
    current_pkgname: RefCell<Option<String>>,
    /// Counts the packages shown, to drop answers about an earlier one.
    selection_generation: Cell<u64>,

    content_stack: gtk::Stack,
    header: Header,
    actions: Actions,
    size: FactsCard,
    source: FactsCard,
    dependencies: DependencyCard,
    dependents: DependencyCard,
    relations: RelationsCard,
    files: FilesCard,

    install_size: Cell<u64>,
    download_size: Cell<u64>,
    current_maintainer: RefCell<String>,
    current_automatic: Cell<Option<bool>>,

    on_mark_changed: MarkChangedCbs,
    on_hold_requested: HoldRequestedCbs,
    on_reinstall_requested: ActionRequestedCbs,
    on_reconfigure_requested: ActionRequestedCbs,
    on_repolock_requested: HoldRequestedCbs,
    on_automatic_requested: HoldRequestedCbs,
    on_jump_to_package: ActionRequestedCbs,
}

impl Inner {
    fn is_current(&self, generation: u64) -> bool {
        self.selection_generation.get() == generation
    }
}

#[derive(Clone)]
pub(crate) struct DetailPane {
    inner: Rc<Inner>,
}

impl DetailPane {
    pub(crate) fn new(store: PackageStore) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.set_height_request(220);
        widget.add_css_class("package-inspector");
        let content_stack = gtk::Stack::new();
        content_stack.set_vexpand(true);
        widget.append(&content_stack);

        let inner = Rc::new(Inner {
            widget,
            store,
            current_pkgname: RefCell::default(),
            selection_generation: Cell::new(0),
            content_stack,
            header: Header::new(),
            actions: Actions::new(),
            size: FactsCard::new("Size & Installation"),
            source: FactsCard::new("Source"),
            dependencies: DependencyCard::new("Dependencies"),
            dependents: DependencyCard::new("Reverse Dependencies"),
            relations: RelationsCard::new(),
            files: FilesCard::new(),
            install_size: Cell::new(0),
            download_size: Cell::new(0),
            current_maintainer: RefCell::default(),
            current_automatic: Cell::new(None),
            on_mark_changed: RefCell::default(),
            on_hold_requested: RefCell::default(),
            on_reinstall_requested: RefCell::default(),
            on_reconfigure_requested: RefCell::default(),
            on_repolock_requested: RefCell::default(),
            on_automatic_requested: RefCell::default(),
            on_jump_to_package: RefCell::default(),
        });
        let stack = &inner.content_stack;
        stack.add_named(&empty_page(), Some("empty"));
        stack.add_named(&content_page(&inner), Some("content"));
        stack.set_visible_child_name("empty");
        actions::wire(&inner);
        files::wire(&inner);
        dependencies::wire(&inner);
        Self { inner }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.inner.widget
    }

    pub(crate) fn connect_mark_changed(&self, f: impl Fn() + 'static) {
        self.inner.on_mark_changed.borrow_mut().push(Box::new(f));
    }

    pub(crate) fn connect_hold_requested(&self, f: impl Fn(String, bool) + 'static) {
        self.inner.on_hold_requested.borrow_mut().push(Box::new(f));
    }

    pub(crate) fn connect_reinstall_requested(&self, f: impl Fn(String) + 'static) {
        self.inner
            .on_reinstall_requested
            .borrow_mut()
            .push(Box::new(f));
    }

    pub(crate) fn connect_reconfigure_requested(&self, f: impl Fn(String) + 'static) {
        self.inner
            .on_reconfigure_requested
            .borrow_mut()
            .push(Box::new(f));
    }

    pub(crate) fn connect_repolock_requested(&self, f: impl Fn(String, bool) + 'static) {
        self.inner
            .on_repolock_requested
            .borrow_mut()
            .push(Box::new(f));
    }

    pub(crate) fn connect_automatic_requested(&self, f: impl Fn(String, bool) + 'static) {
        self.inner
            .on_automatic_requested
            .borrow_mut()
            .push(Box::new(f));
    }

    pub(crate) fn connect_jump_to_package(&self, f: impl Fn(String) + 'static) {
        self.inner.on_jump_to_package.borrow_mut().push(Box::new(f));
    }

    pub(crate) fn refresh_actions(&self) {
        actions::update(&self.inner, None);
    }

    pub(crate) fn show_package(&self, pkg: Option<&Package>) {
        let inner = &self.inner;
        let generation = inner.selection_generation.get().wrapping_add(1);
        inner.selection_generation.set(generation);
        *inner.current_pkgname.borrow_mut() = pkg.map(|p| p.name.clone());
        inner.files.reset();
        let Some(pkg) = pkg else {
            inner.content_stack.set_visible_child_name("empty");
            actions::update(inner, None);
            return;
        };
        inner.content_stack.set_visible_child_name("content");
        inner.header.show(pkg);
        inner.install_size.set(pkg.install_size);
        inner.download_size.set(pkg.download_size);
        *inner.current_maintainer.borrow_mut() = pkg.maintainer.clone();
        show_extra_info(inner, None);
        inner
            .files
            .card
            .set_visible(pkg.state != PkgState::NotInstalled);
        inner.dependencies.show_loading();
        inner.dependents.show_loading();
        load(inner, &pkg.name, generation);
        actions::update(inner, Some(pkg));
    }
}

fn empty_page() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
    page.set_valign(gtk::Align::Center);
    page.set_halign(gtk::Align::Center);
    page.set_vexpand(true);
    page.set_hexpand(true);
    let icon = gtk::Image::from_icon_name("package-x-generic-symbolic");
    icon.set_pixel_size(40);
    icon.add_css_class("dim-label");
    let title = gtk::Label::new(Some("Select a package to view details"));
    title.add_css_class("dim-label");
    let hint = gtk::Label::new(Some(
        "Choose a package from the list to see its description, size, \
         dependencies and available actions here.",
    ));
    hint.add_css_class("dim-label");
    hint.set_wrap(true);
    hint.set_justify(gtk::Justification::Center);
    hint.set_max_width_chars(40);
    page.append(&icon);
    page.append(&title);
    page.append(&hint);
    page
}

fn content_page(inner: &Inner) -> gtk::ScrolledWindow {
    let header = cards::card();
    header.append(&inner.header.root);
    header.append(&inner.actions.main_row);
    header.append(&inner.actions.icon_row);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 12);
    column.set_hexpand(true);
    for card in [
        &header,
        &inner.size.card,
        &inner.source.card,
        &inner.dependencies.card,
        &inner.dependents.card,
        &inner.relations.card,
        &inner.files.card,
    ] {
        column.append(card);
    }
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_child(Some(&column));
    scroll
}

/// Asks for what the package list does not know.
fn load(inner: &Rc<Inner>, name: &str, generation: u64) {
    let pane = inner.clone();
    inner.store.get_extra_info_async(name, move |extra| {
        apply_extra_info(&pane, generation, extra);
    });
    let pane = inner.clone();
    inner.store.get_deps_async(name, move |names| {
        if pane.is_current(generation) {
            pane.dependencies.show(names, &pane.store);
        }
    });
    let pane = inner.clone();
    inner.store.get_rdeps_async(name, move |names| {
        if pane.is_current(generation) {
            pane.dependents.show(names, &pane.store);
        }
    });
}

fn apply_extra_info(inner: &Inner, generation: u64, extra: Option<PackageExtraInfo>) {
    if !inner.is_current(generation) {
        return;
    }
    if let Some(extra) = extra.as_ref().filter(|extra| extra.download_size > 0) {
        inner.download_size.set(extra.download_size);
    }
    show_extra_info(inner, extra.as_ref());
}

fn show_extra_info(inner: &Inner, extra: Option<&PackageExtraInfo>) {
    inner.size.show(cards::size_facts(inner, extra));
    inner.source.show(cards::source_facts(inner, extra));
    inner.relations.show(extra);

    let automatic = extra
        .filter(|extra| extra.has_automatic_install)
        .map(|extra| extra.automatic_install);
    inner.current_automatic.set(automatic);
    let toggle = &inner.actions.automatic;
    toggle.root.set_visible(automatic.is_some());
    match automatic {
        Some(true) => toggle.show(
            true,
            "Mark as manually installed",
            "Mark as Manually Installed — won't be offered for orphan cleanup",
        ),
        Some(false) => toggle.show(
            false,
            "Mark as dependency",
            "Mark as Automatically Installed — eligible for orphan cleanup \
             if nothing ends up needing it",
        ),
        None => {}
    }
}

/// Inject replies in the order a delayed worker can deliver them after A/B/A.
#[cfg(test)]
pub(crate) fn smoke_test_metadata_replies() {
    let pane = DetailPane::new(PackageStore::new());
    let pkg = |name: &str| Package {
        name: name.into(),
        download_size: 42,
        ..Package::default()
    };
    pane.show_package(Some(&pkg("first")));
    let old = pane.inner.selection_generation.get();
    pane.show_package(Some(&pkg("second")));
    pane.show_package(Some(&pkg("first")));
    let current = pane.inner.selection_generation.get();
    let reply = |size| {
        Some(PackageExtraInfo {
            download_size: size,
            ..PackageExtraInfo::default()
        })
    };
    apply_extra_info(&pane.inner, current, reply(84));
    assert_eq!(pane.inner.download_size.get(), 84);
    apply_extra_info(&pane.inner, old, reply(999));
    assert_eq!(
        pane.inner.download_size.get(),
        84,
        "an old reply for the same name must not overwrite the new view"
    );
    pane.show_package(None);
    apply_extra_info(&pane.inner, current, reply(999));
    assert_eq!(
        pane.inner.download_size.get(),
        84,
        "clearing selection invalidates pending replies"
    );
}
