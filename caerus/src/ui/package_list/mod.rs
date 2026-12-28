// SPDX-License-Identifier: GPL-3.0-or-later
//! The package table: its columns, search and filters, and marking packages.
mod columns;
mod layout;
mod marks;
mod results;
mod view;

use crate::backend::custom_filters::ActiveFilter;
use crate::backend::package::{FilterMode, Package, PackageObject, PkgMark, PkgState};
use crate::backend::package_store::PackageStore;
use crate::backend::table_columns;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type PackageSelectedCbs = RefCell<Vec<Box<dyn Fn(Option<Package>)>>>;
type MarksChangedCbs = RefCell<Vec<Box<dyn Fn()>>>;
type ForceRemoveCbs = RefCell<Vec<Box<dyn Fn(Vec<String>)>>>;

struct Inner {
    widget: gtk::Box,
    store: PackageStore,
    custom_filter: gtk::CustomFilter,
    current_filter: RefCell<ActiveFilter>,
    current_search: RefCell<String>,
    search_name_only: Cell<bool>,
    current_repo_filter: RefCell<Option<String>>,
    selection: RefCell<Option<gtk::MultiSelection>>,
    column_view: RefCell<Option<gtk::ColumnView>>,
    narrow: Cell<bool>,
    wide_columns: RefCell<Vec<(gtk::ColumnViewColumn, bool)>>,
    column_save: RefCell<Option<glib::SourceId>>,
    on_package_selected: PackageSelectedCbs,
    on_marks_changed: MarksChangedCbs,
    on_reset_filters: RefCell<Vec<Box<dyn Fn()>>>,
    on_force_remove: ForceRemoveCbs,
    search_sorter: RefCell<Option<gtk::CustomSorter>>,
    result_stack: gtk::Stack,
    message: gtk::Label,
    filter_summary: gtk::Label,
    load_message: RefCell<Option<String>>,
}

#[derive(Clone)]
pub(crate) struct PackageList {
    inner: Rc<Inner>,
}

fn pkg_of(obj: &glib::Object) -> PackageObject {
    obj.clone()
        .downcast::<PackageObject>()
        .unwrap_or_else(|_| glib::Object::new::<PackageObject>())
}

impl PackageList {
    pub(crate) fn new(store: PackageStore) -> Self {
        let custom_filter = gtk::CustomFilter::new(|_| true);
        let inner = Rc::new(Inner {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0),
            store,
            custom_filter,
            current_filter: RefCell::new(ActiveFilter::Preset(FilterMode::All)),
            current_search: RefCell::new(String::new()),
            search_name_only: Cell::new(false),
            current_repo_filter: RefCell::new(None),
            selection: RefCell::new(None),
            column_view: RefCell::new(None),
            narrow: Cell::new(false),
            wide_columns: RefCell::new(Vec::new()),
            column_save: RefCell::new(None),
            on_package_selected: RefCell::new(Vec::new()),
            on_marks_changed: RefCell::new(Vec::new()),
            on_reset_filters: RefCell::new(Vec::new()),
            on_force_remove: RefCell::new(Vec::new()),
            search_sorter: RefCell::new(None),
            result_stack: gtk::Stack::new(),
            message: gtk::Label::new(None),
            filter_summary: gtk::Label::new(None),
            load_message: RefCell::new(None),
        });

        view::build(&inner);

        Self { inner }
    }

    pub(crate) fn connect_reset_filters(&self, callback: impl Fn() + 'static) {
        self.inner
            .on_reset_filters
            .borrow_mut()
            .push(Box::new(callback));
    }
    pub(crate) fn set_loading(&self, loading: bool) {
        *self.inner.load_message.borrow_mut() = loading.then(|| "Loading packages…".into());
        results::update_results(&self.inner);
    }
    pub(crate) fn set_error(&self, message: &str) {
        *self.inner.load_message.borrow_mut() = Some(format!(
            "Could not load packages: {message}. Use Refresh to try again."
        ));
        results::update_results(&self.inner);
    }
    #[cfg(test)]
    pub(crate) fn assert_compact_layout(&self) {
        fn label_y(widget: &gtk::Widget, root: &gtk::ColumnView, text: &str) -> Option<f32> {
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                if label.text() == text && label.is_mapped() {
                    return label.compute_bounds(root).map(|bounds| bounds.y());
                }
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(y) = label_y(&widget, root, text) {
                    return Some(y);
                }
                child = widget.next_sibling();
            }
            None
        }
        let view = self.inner.column_view.borrow().clone().unwrap();
        let first =
            label_y(view.upcast_ref(), &view, "firefox").expect("first package row is mapped");
        let second =
            label_y(view.upcast_ref(), &view, "firefox-esr").expect("second package row is mapped");
        let row_height = (second - first).abs();
        assert!(
            row_height > 0.0 && row_height <= 34.0,
            "compact row height was {row_height}"
        );
        let sizes = view
            .columns()
            .iter::<gtk::ColumnViewColumn>()
            .flatten()
            .find(|column| column.title().as_deref() == Some("Download Size"))
            .unwrap();
        sizes.set_visible(true);
        self.set_narrow(true);
        assert!(!sizes.is_visible());
        let narrow_layout = layout::current(&self.inner, &view);
        assert!(
            narrow_layout
                .columns
                .iter()
                .find(|c| c.key == "download-size")
                .unwrap()
                .visible,
            "narrow mode's temporary hide must not count as the user's choice"
        );
        self.set_narrow(false);
        assert!(
            sizes.is_visible(),
            "responsive changes must preserve optional column choices"
        );
        // Choices made in the columns popover while narrow survive widening.
        sizes.set_visible(false);
        self.set_narrow(true);
        sizes.set_visible(true);
        self.set_narrow(false);
        assert!(sizes.is_visible(), "a column enabled while narrow stays on");
        self.set_narrow(true);
        sizes.set_visible(true);
        sizes.set_visible(false);
        self.set_narrow(false);
        assert!(
            !sizes.is_visible(),
            "a column disabled while narrow stays off"
        );
    }

    #[cfg(test)]
    pub(crate) fn assert_cached_rows_survive_refresh(&self) {
        let before = self.visible_counts().0;
        self.set_loading(true);
        assert_eq!(
            self.inner.result_stack.visible_child_name().as_deref(),
            Some("list")
        );
        assert_eq!(self.visible_counts().0, before);
        self.set_error("fixture reload failure");
        assert_eq!(
            self.inner.result_stack.visible_child_name().as_deref(),
            Some("list")
        );
        self.set_loading(false);
    }

    /// Expects an unmarked upgradable package at row 0.
    #[cfg(test)]
    pub(crate) fn assert_activation_toggles_marks(&self) {
        let before = self.inner.store.count_marked();
        let view = self.inner.column_view.borrow().clone().unwrap();
        view.emit_by_name::<()>("activate", &[&0u32]);
        assert_eq!(
            self.inner.store.count_marked(),
            before + 1,
            "double-click marks an upgradable package, as in 0.7"
        );
        view.emit_by_name::<()>("activate", &[&0u32]);
        assert_eq!(
            self.inner.store.count_marked(),
            before,
            "a second double-click unmarks it"
        );
    }

    /// Force removal runs immediately, so the window owns it.
    pub(crate) fn connect_force_remove(&self, callback: impl Fn(Vec<String>) + 'static) {
        self.inner
            .on_force_remove
            .borrow_mut()
            .push(Box::new(callback));
    }

    pub(crate) fn selected(&self) -> Vec<Package> {
        self.inner
            .selection
            .borrow()
            .as_ref()
            .map(selected_packages)
            .unwrap_or_default()
    }

    pub(crate) fn set_narrow(&self, narrow: bool) {
        layout::set_narrow(&self.inner, narrow);
    }

    /// Saves a column layout change still waiting out its debounce and waits
    /// for every queued write (one the debounce already handed to the
    /// writer included); for window close.
    pub(crate) fn flush_column_layout(&self) {
        if let Some(pending) = self.inner.column_save.take() {
            pending.remove();
            layout::save_now(&self.inner);
        }
        table_columns::flush();
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.inner.widget
    }

    pub(crate) fn connect_package_selected(&self, f: impl Fn(Option<Package>) + 'static) {
        self.inner
            .on_package_selected
            .borrow_mut()
            .push(Box::new(f));
    }
    pub(crate) fn connect_marks_changed(&self, f: impl Fn() + 'static) {
        self.inner.on_marks_changed.borrow_mut().push(Box::new(f));
    }

    pub(crate) fn select_all(&self) {
        if let Some(selection) = self.inner.selection.borrow().as_ref() {
            selection.select_all();
        }
    }

    pub(crate) fn select_package_by_name(&self, pkgname: &str) -> bool {
        let (Some(selection), Some(column_view)) = (
            self.inner.selection.borrow().clone(),
            self.inner.column_view.borrow().clone(),
        ) else {
            return false;
        };
        let n = selection.n_items();
        for i in 0..n {
            let Some(obj) = selection.item(i) else {
                continue;
            };
            if pkg_of(&obj).name() == pkgname {
                selection.select_item(i, true);
                column_view.scroll_to(i, None, gtk::ListScrollFlags::FOCUS, None);
                return true;
            }
        }
        false
    }

    pub(crate) fn request_remove(&self, root: Option<gtk::Window>, pkg: &Package) {
        if marks::mark_applies_to(pkg, PkgMark::Remove) {
            marks::request_remove_with_confirm(
                root,
                &self.inner,
                &pkg.name,
                PkgMark::Remove,
                |_| {},
            );
        }
    }

    pub(crate) fn delete_selected(&self, root: Option<gtk::Window>) {
        let pkgs = {
            let selection = self.inner.selection.borrow();
            let Some(selection) = selection.as_ref() else {
                return;
            };
            selected_packages(selection)
        };
        match pkgs.as_slice() {
            [] => {}
            [pkg] => self.request_remove(root, pkg),
            _ => marks::request_bulk_remove_with_confirm(root, &self.inner, &pkgs, PkgMark::Remove),
        }
    }

    pub(crate) fn set_filter(&self, filter: ActiveFilter) {
        let filter = match filter {
            ActiveFilter::Custom {
                name,
                patterns,
                kind,
            } => ActiveFilter::Custom {
                name,
                kind,
                patterns: patterns.into_iter().map(|p| p.to_lowercase()).collect(),
            },
            preset => preset,
        };
        *self.inner.current_filter.borrow_mut() = filter;
        self.refilter();
    }
    pub(crate) fn set_search(&self, query: &str) {
        let normalized = query.trim().to_lowercase();
        // SearchEntry can emit a delayed duplicate after a package jump. A
        // redundant filter rebuild would discard the selection we just made.
        if *self.inner.current_search.borrow() == normalized {
            return;
        }
        *self.inner.current_search.borrow_mut() = normalized;
        if let Some(sorter) = self.inner.search_sorter.borrow().as_ref() {
            sorter.changed(gtk::SorterChange::Different);
        }
        self.refilter();
        if let Some(view) = self.inner.column_view.borrow().as_ref() {
            let weak = view.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(view) = weak.upgrade() {
                    if view.root().is_some()
                        && view.model().is_some_and(|model| model.n_items() > 0)
                    {
                        view.scroll_to(0, None, gtk::ListScrollFlags::NONE, None);
                    }
                }
            });
        }
    }
    pub(crate) fn set_search_mode(&self, name_only: bool) {
        self.inner.search_name_only.set(name_only);
        self.refilter();
    }
    pub(crate) fn set_repository_filter(&self, repo: Option<String>) {
        *self.inner.current_repo_filter.borrow_mut() = repo;
        self.refilter();
    }
    fn refilter(&self) {
        self.inner
            .custom_filter
            .changed(gtk::FilterChange::Different);
        results::update_results(&self.inner);
    }

    pub(crate) fn has_active_search(&self) -> bool {
        !self.inner.current_search.borrow().is_empty()
    }

    pub(crate) fn has_active_filters(&self) -> bool {
        self.has_active_search()
            || !matches!(
                &*self.inner.current_filter.borrow(),
                ActiveFilter::Preset(FilterMode::All)
            )
            || self.inner.current_repo_filter.borrow().is_some()
    }

    pub(crate) fn visible_counts(&self) -> (u32, u32, u32) {
        let mut installed = 0u32;
        let mut not_installed = 0u32;
        let mut total = 0u32;
        if let Some(selection) = self.inner.selection.borrow().as_ref() {
            let n = selection.n_items();
            for i in 0..n {
                let Some(obj) = selection.item(i) else {
                    continue;
                };
                total += 1;
                match pkg_of(&obj).pkg().state {
                    PkgState::NotInstalled => not_installed += 1,
                    _ => installed += 1,
                }
            }
        }
        (total, installed, not_installed)
    }

    pub(crate) fn available_repositories(&self) -> Vec<String> {
        let mut set = std::collections::HashSet::new();
        let n = self.inner.store.list().n_items();
        for i in 0..n {
            if let Some(obj) = self.inner.store.list().item(i) {
                if let Some(repo) = &pkg_of(&obj).pkg().repository {
                    set.insert(repo.clone());
                }
            }
        }
        let mut out: Vec<String> = set.into_iter().collect();
        out.sort();
        out
    }
}

fn selected_packages(selection: &gtk::MultiSelection) -> Vec<Package> {
    let n = selection.n_items();
    let mut out = Vec::new();
    for i in 0..n {
        if selection.is_selected(i) {
            if let Some(obj) = selection.item(i) {
                out.push(pkg_of(&obj).pkg().clone());
            }
        }
    }
    out
}
