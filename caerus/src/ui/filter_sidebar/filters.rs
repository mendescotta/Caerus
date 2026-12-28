// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of package filters: the built-in ones and the user's own.
use super::row::{named_row, sidebar_list};
use crate::backend::custom_filters::{ActiveFilter, CustomFilters, FilterKind};
use crate::backend::package::FilterMode;
use crate::ui::custom_filters_dialog;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// In the order of `FilterMode::from_row_index`.
const PRESETS: [(&str, &str); 9] = [
    ("view-list-symbolic", "All"),
    ("object-select-symbolic", "Installed"),
    ("list-remove-symbolic", "Not Installed"),
    ("software-update-urgent-symbolic", "Upgradable"),
    ("media-playback-pause-symbolic", "On Hold"),
    ("starred-symbolic", "Marked"),
    ("edit-clear-symbolic", "Orphaned"),
    ("repo-lock-symbolic", "Repo-Locked"),
    ("dialog-question-symbolic", "Unmaintained"),
];
const NUM_PRESET_ROWS: i32 = PRESETS.len() as i32;

pub(crate) fn filter_label(filter: &ActiveFilter) -> String {
    match filter {
        ActiveFilter::Custom { name, .. } => name.clone(),
        ActiveFilter::Preset(mode) => match mode {
            FilterMode::All => "All packages",
            FilterMode::Installed => "Installed",
            FilterMode::NotInstalled => "Not installed",
            FilterMode::Upgradable => "Upgradable",
            FilterMode::OnHold => "On hold",
            FilterMode::Marked => "Pending changes",
            FilterMode::Orphaned => "Orphaned",
            FilterMode::RepoLocked => "Repository locked",
            FilterMode::Unmaintained => "Unmaintained",
        }
        .to_string(),
    }
}

type Listeners = RefCell<Vec<Box<dyn Fn(ActiveFilter)>>>;

pub(super) struct FilterList {
    pub(super) list: gtk::ListBox,
    custom: Rc<RefCell<CustomFilters>>,
    on_changed: Listeners,
}

impl FilterList {
    pub(super) fn new() -> Rc<Self> {
        let list = sidebar_list(gtk::SelectionMode::Single);
        for (icon, label) in PRESETS {
            list.append(&named_row(icon, label));
        }
        if cfg!(feature = "apk") {
            for index in [4, 6, 7, 8] {
                if let Some(row) = list.row_at_index(index) {
                    row.set_sensitive(false);
                    row.set_tooltip_text(Some("This package state is unavailable with APK"));
                    row.update_property(&[gtk::accessible::Property::Description(
                        "This package state is unavailable with APK",
                    )]);
                }
            }
        }

        list.set_header_func(move |row, _before| {
            if row.index() == NUM_PRESET_ROWS {
                row.set_header(Some(&gtk::Separator::new(gtk::Orientation::Horizontal)));
            } else {
                row.set_header(None::<&gtk::Widget>);
            }
        });

        let filters = Rc::new(Self {
            list,
            custom: Rc::new(RefCell::new(CustomFilters::load())),
            on_changed: RefCell::default(),
        });
        for f in filters.custom.borrow().list() {
            filters.list.append(&custom_filter_row(&f.name, f.kind));
        }
        let weak = Rc::downgrade(&filters);
        filters.list.connect_row_selected(move |_, row| {
            let (Some(row), Some(filters)) = (row, weak.upgrade()) else {
                return;
            };
            let filter = filters.filter_at(row.index());
            for cb in filters.on_changed.borrow().iter() {
                cb(filter.clone());
            }
        });
        filters.select_all();
        filters
    }

    pub(super) fn connect_changed(&self, f: impl Fn(ActiveFilter) + 'static) {
        self.on_changed.borrow_mut().push(Box::new(f));
    }

    pub(super) fn select_all(&self) {
        self.list.select_row(self.list.row_at_index(0).as_ref());
    }

    fn filter_at(&self, index: i32) -> ActiveFilter {
        if index < NUM_PRESET_ROWS {
            return ActiveFilter::Preset(FilterMode::from_row_index(index));
        }
        let custom = self.custom.borrow();
        custom
            .list()
            .get((index - NUM_PRESET_ROWS) as usize)
            .map_or(ActiveFilter::Preset(FilterMode::All), |f| {
                ActiveFilter::Custom {
                    name: f.name.clone(),
                    patterns: f.patterns.clone(),
                    kind: f.kind,
                }
            })
    }

    /// The row below the filters that opens the editor for custom ones.
    pub(super) fn edit_list(self: &Rc<Self>) -> gtk::ListBox {
        let list = sidebar_list(gtk::SelectionMode::None);
        list.append(&named_row(
            "applications-system-symbolic",
            "Edit Custom Filters\u{2026}",
        ));
        let weak = Rc::downgrade(self);
        list.connect_row_activated(move |list, _| {
            let Some(filters) = weak.upgrade() else {
                return;
            };
            let root = list.root().and_downcast::<gtk::Window>();
            custom_filters_dialog::show(root, filters.custom.clone(), move || {
                filters.refresh_custom_rows();
            });
        });
        list
    }

    fn refresh_custom_rows(&self) {
        let previously_selected = self
            .list
            .selected_row()
            .map(|r| r.index())
            .filter(|&i| i >= NUM_PRESET_ROWS)
            .and_then(|i| {
                self.custom
                    .borrow()
                    .list()
                    .get((i - NUM_PRESET_ROWS) as usize)
                    .map(|f| f.name.clone())
            });

        while let Some(row) = self.list.row_at_index(NUM_PRESET_ROWS) {
            self.list.remove(&row);
        }
        for f in self.custom.borrow().list() {
            self.list.append(&custom_filter_row(&f.name, f.kind));
        }
        self.list.invalidate_headers();

        let restore_index = previously_selected
            .as_ref()
            .and_then(|name| {
                self.custom
                    .borrow()
                    .list()
                    .iter()
                    .position(|f| &f.name == name)
            })
            .map_or(0, |pos| pos as i32 + NUM_PRESET_ROWS);

        if let Some(row) = self.list.row_at_index(restore_index) {
            self.list.select_row(Some(&row));
        }
    }
}

fn custom_filter_row(name: &str, kind: FilterKind) -> gtk::ListBoxRow {
    let icon = match kind {
        FilterKind::Exclude => "list-remove-symbolic",
        FilterKind::IncludeOnly => "object-select-symbolic",
    };
    named_row(icon, name)
}
