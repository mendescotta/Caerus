// SPDX-License-Identifier: GPL-3.0-or-later
//! Which columns the package table shows, in what order, width and sort: the
//! user's choice, kept between runs, and what a narrow window hides.
use super::Inner;
use crate::backend::table_columns::{self, ColumnChoice, ColumnSpec, Layout, SortChoice};
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

const COLUMNS_TABLE: &str = "package-list";

/// Defaults of every column, in display order; the keys are the ids set in
/// `columns`.
pub(super) fn specs() -> [ColumnSpec; 9] {
    let spec = |key, visible, toggleable, width, sortable| ColumnSpec {
        key,
        visible,
        toggleable,
        width,
        sortable,
    };
    [
        spec("check", true, false, None, false),
        spec("icon", true, false, None, true),
        spec("name", true, false, Some(200), true),
        spec("description", true, true, Some(320), true),
        spec("installed", true, true, Some(110), !cfg!(feature = "apk")),
        spec("available", true, true, Some(110), !cfg!(feature = "apk")),
        spec("state", false, true, Some(116), true),
        spec("install-size", true, true, Some(110), true),
        spec("download-size", true, true, Some(110), true),
    ]
}

fn column_key(column: &gtk::ColumnViewColumn) -> String {
    column.id().map(|id| id.to_string()).unwrap_or_default()
}

/// Applies the saved order, visibility, widths and sort. Runs before any
/// change handler is connected, so restoring saves nothing.
pub(super) fn restore(view: &gtk::ColumnView) {
    let specs = specs();
    let layout = table_columns::resolve(&table_columns::load(COLUMNS_TABLE), &specs);
    let columns: Vec<gtk::ColumnViewColumn> = view
        .columns()
        .iter::<gtk::ColumnViewColumn>()
        .flatten()
        .collect();
    let shown: Vec<String> = columns.iter().map(column_key).collect();
    let wanted: Vec<&str> = layout.columns.iter().map(|c| c.key.as_str()).collect();
    // Moving columns clears the view's sort, so leave the order alone when
    // it already matches.
    let reorder = shown != wanted;
    for (position, choice) in layout.columns.iter().enumerate() {
        let Some(column) = columns.iter().find(|c| column_key(c) == choice.key) else {
            continue;
        };
        if reorder {
            // A column already in a view cannot be inserted again; move it.
            view.remove_column(column);
            view.insert_column(position as u32, column);
        }
        column.set_visible(choice.visible);
        if let Some(width) = choice.width {
            column.set_fixed_width(width);
        }
    }
    let sort = table_columns::effective_sort(&layout, "name");
    if let Some(column) = columns.iter().find(|c| column_key(c) == sort.key) {
        let order = if sort.descending {
            gtk::SortType::Descending
        } else {
            gtk::SortType::Ascending
        };
        view.sort_by_column(Some(column), order);
    }
}

/// What the user has chosen, not what is on screen: a column that narrow
/// mode hides temporarily counts as it was before.
pub(super) fn current(inner: &Inner, view: &gtk::ColumnView) -> Layout {
    let specs = specs();
    let columns = view
        .columns()
        .iter::<gtk::ColumnViewColumn>()
        .flatten()
        .filter_map(|column| {
            let key = column_key(&column);
            let spec = specs.iter().find(|s| s.key == key)?;
            let visible = inner
                .wide_columns
                .borrow()
                .iter()
                .find(|(c, _)| c == &column)
                .map_or_else(|| column.is_visible(), |(_, visible)| *visible);
            let width = Some(column.fixed_width())
                .filter(|w| *w != 0)
                .and_then(|w| table_columns::width_override(spec, w));
            Some(ColumnChoice {
                key,
                visible,
                width,
            })
        })
        .collect();
    let sort = view
        .sorter()
        .and_downcast::<gtk::ColumnViewSorter>()
        .and_then(|sorter| {
            let column = sorter.primary_sort_column()?;
            Some(SortChoice {
                key: column_key(&column),
                descending: sorter.primary_sort_order() == gtk::SortType::Descending,
            })
        });
    Layout { columns, sort }
}

/// Saves the layout without blocking the GTK thread on file I/O.
fn save(inner: &Inner) {
    let Some(view) = inner.column_view.borrow().clone() else {
        return;
    };
    table_columns::save_queued(COLUMNS_TABLE, &current(inner, &view));
}

/// Close-time save: waits for the file, after any queued writes.
pub(super) fn save_now(inner: &Inner) {
    let Some(view) = inner.column_view.borrow().clone() else {
        return;
    };
    table_columns::save(COLUMNS_TABLE, &current(inner, &view));
}

/// Saves once the layout stops changing: a drag or resize fires many
/// notifications.
fn schedule_save(inner: &Rc<Inner>) {
    if let Some(pending) = inner.column_save.take() {
        pending.remove();
    }
    let weak = Rc::downgrade(inner);
    let id = glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        // Fired, so the id is spent; drop it before anything can remove it.
        inner.column_save.take();
        save(&inner);
    });
    *inner.column_save.borrow_mut() = Some(id);
}

pub(super) fn watch(inner: &Rc<Inner>, view: &gtk::ColumnView) {
    for column in view.columns().iter::<gtk::ColumnViewColumn>().flatten() {
        let weak = Rc::downgrade(inner);
        column.connect_visible_notify({
            let weak = weak.clone();
            move |_| {
                if let Some(inner) = weak.upgrade() {
                    schedule_save(&inner);
                }
            }
        });
        column.connect_fixed_width_notify(move |_| {
            if let Some(inner) = weak.upgrade() {
                schedule_save(&inner);
            }
        });
    }
    let weak = Rc::downgrade(inner);
    view.columns().connect_items_changed(move |_, _, _, _| {
        if let Some(inner) = weak.upgrade() {
            schedule_save(&inner);
        }
    });
    if let Some(sorter) = view.sorter() {
        let weak = Rc::downgrade(inner);
        sorter.connect_changed(move |_, _| {
            if let Some(inner) = weak.upgrade() {
                schedule_save(&inner);
            }
        });
    }
}

/// Narrow leaves only the name, the state and what has no title, without
/// counting that as the user's choice.
pub(super) fn set_narrow(inner: &Inner, narrow: bool) {
    if inner.narrow.replace(narrow) == narrow {
        return;
    }
    // Hiding or showing a column fires its popover toggle synchronously,
    // so never hold the `wide_columns` borrow across `set_visible`.
    if narrow {
        if let Some(view) = inner.column_view.borrow().as_ref() {
            let mut saved = Vec::new();
            for column in view.columns().iter::<gtk::ColumnViewColumn>().flatten() {
                if column.title().as_deref() == Some("Package") {
                    column.set_expand(true);
                }
                if !matches!(
                    column.title().as_deref(),
                    None | Some("" | "Package" | "State")
                ) {
                    saved.push((column.clone(), column.is_visible()));
                    column.set_visible(false);
                }
            }
            *inner.wide_columns.borrow_mut() = saved;
        }
    } else {
        if let Some(view) = inner.column_view.borrow().as_ref() {
            for column in view.columns().iter::<gtk::ColumnViewColumn>().flatten() {
                if column.title().as_deref() == Some("Package") {
                    column.set_expand(false);
                }
            }
        }
        let saved = std::mem::take(&mut *inner.wide_columns.borrow_mut());
        for (column, visible) in saved {
            column.set_visible(visible);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::package_store::PackageStore;
    use crate::ui::package_list::PackageList;

    fn pump(duration: std::time::Duration) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + duration;
        while std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Restores the scratch directory, even on panic. Declared before the
    /// gate's release sender so that sender drops (and frees the writer) first.
    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            table_columns::flush();
            table_columns::set_test_dir(None);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn closing_waits_for_a_column_layout_the_debounce_already_queued() {
        crate::ui::run_on_gtk_thread(|| {
            let dir = std::env::temp_dir().join(format!(
                "caerus-columns-flush-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let _scratch = Scratch(dir.clone());
            table_columns::set_test_dir(Some(dir.clone()));
            let file = dir.join(format!("columns-{COLUMNS_TABLE}.conf"));

            let list = PackageList::new(PackageStore::new());
            // Let any save from building the view land, then start clean.
            pump(std::time::Duration::from_millis(600));
            list.flush_column_layout();
            let _ = std::fs::remove_file(&file);

            let view = list.inner.column_view.borrow().clone().unwrap();
            let sizes = view
                .columns()
                .iter::<gtk::ColumnViewColumn>()
                .flatten()
                .find(|column| column.title().as_deref() == Some("Download Size"))
                .unwrap();
            let wanted = !sizes.is_visible();

            let (reached, release) = table_columns::arm_write_gate();
            sizes.set_visible(wanted);
            // The debounce fires and hands the layout to the writer, which
            // stops at the gate before writing.
            let mut waited = 0;
            while list.inner.column_save.borrow().is_some() && waited < 100 {
                pump(std::time::Duration::from_millis(50));
                waited += 1;
            }
            assert!(
                list.inner.column_save.borrow().is_none(),
                "the debounce should have fired"
            );
            reached
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the writer should reach the gate");
            assert!(!file.exists(), "the held writer must not have written yet");

            // Release the writer only once flush has queued its barrier and
            // is about to wait; the helper records whether flush had already
            // returned by then. Dropping `release` on a timeout also frees
            // the writer, so a failure cannot hang the test.
            let waiting = table_columns::arm_flush_signal();
            let returned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = returned.clone();
            let releaser = std::thread::spawn(move || {
                let started = waiting
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .is_ok();
                let still_waiting = !seen.load(std::sync::atomic::Ordering::SeqCst);
                let _ = release.send(());
                started && still_waiting
            });
            list.flush_column_layout();
            returned.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(
                releaser.join().unwrap(),
                "flush must still be waiting while the writer is held"
            );
            assert!(file.exists(), "window close must wait for the queued write");
            let saved = table_columns::load(COLUMNS_TABLE);
            let column = saved
                .columns
                .iter()
                .find(|c| c.key == "download-size")
                .expect("the saved layout lists the column");
            assert_eq!(column.visible, wanted);
        });
    }
}
