// SPDX-License-Identifier: GPL-3.0-or-later
//! Building the package table and the line above it.
use super::results::update_results;
use super::{columns, layout, marks, pkg_of, results, Inner};
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

/// Fills the widget of `inner`.
pub(super) fn build(inner: &Rc<Inner>) {
    inner.widget.set_vexpand(true);
    let listed = inner.clone();
    inner
        .custom_filter
        .set_filter_func(move |object| results::lists(&listed, &pkg_of(object).pkg()));
    let filter_model =
        gtk::FilterListModel::new(Some(inner.store.list()), Some(inner.custom_filter.clone()));
    let sort_model = gtk::SortListModel::new(Some(filter_model), None::<gtk::Sorter>);
    let selection = selection(inner, &sort_model);
    let column_view = column_view(inner, &selection);
    let columns = columns::all(inner, &selection);
    for column in &columns {
        column_view.append_column(column);
    }
    set_sorting(inner, &sort_model, &column_view);
    {
        let inner = inner.clone();
        column_view.connect_activate(move |view, position| {
            let Some(obj) = selection.item(position).map(|o| pkg_of(&o)) else {
                return;
            };
            let root = view.root().and_downcast::<gtk::Window>();
            marks::toggle_mark(root, &inner, &obj);
        });
    }

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&column_view));
    let columns_button = columns_button(inner, &columns);
    layout::restore(&column_view);
    layout::watch(inner, &column_view);
    inner.widget.append(&filter_bar(inner, &columns_button));
    inner.result_stack.set_vexpand(true);
    inner.result_stack.add_named(&scroll, Some("list"));
    inner.message.set_wrap(true);
    inner.message.set_justify(gtk::Justification::Center);
    inner.message.set_margin_start(20);
    inner.message.set_margin_end(20);
    inner
        .result_stack
        .add_named(&inner.message, Some("message"));
    inner.widget.append(&inner.result_stack);
    {
        let weak = Rc::downgrade(inner);
        sort_model.connect_items_changed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                update_results(&inner);
            }
        });
    }
    update_results(inner);
    keep_scroll_position(&column_view, &scroll);
}

/// GTK scrolls to the selection after every sort; go back to where the user was.
fn keep_scroll_position(column_view: &gtk::ColumnView, scroll: &gtk::ScrolledWindow) {
    if let Some(sorter) = column_view.sorter() {
        let vadj = scroll.vadjustment();
        sorter.connect_changed(move |_, _| {
            let saved = vadj.value();
            let vadj = vadj.clone();
            glib::source::idle_add_local_once(move || {
                vadj.set_value(saved);
            });
        });
    }
}

fn selection(inner: &Rc<Inner>, model: &gtk::SortListModel) -> gtk::MultiSelection {
    let selection = gtk::MultiSelection::new(Some(model.clone()));
    *inner.selection.borrow_mut() = Some(selection.clone());
    let inner_s = inner.clone();
    selection.connect_selection_changed(move |model, _pos, _n| {
        let bitset = model.selection();
        let pkg = if bitset.size() == 1 {
            model
                .item(bitset.minimum())
                .map(|obj| pkg_of(&obj).pkg().clone())
        } else {
            None
        };
        for cb in inner_s.on_package_selected.borrow().iter() {
            cb(pkg.clone());
        }
    });
    selection
}

/// Name relevance first while searching, then the column the user sorts by.
fn set_sorting(inner: &Rc<Inner>, model: &gtk::SortListModel, column_view: &gtk::ColumnView) {
    let ranking = {
        let weak = Rc::downgrade(inner);
        gtk::CustomSorter::new(move |a, b| {
            let Some(inner) = weak.upgrade() else {
                return gtk::Ordering::Equal;
            };
            let query = inner.current_search.borrow();
            if query.is_empty() {
                return gtk::Ordering::Equal;
            }
            let a = pkg_of(a);
            let b = pkg_of(b);
            let rank = |name: &str| results::search_rank(name, &query);
            let order = rank(&a.pkg().name).cmp(&rank(&b.pkg().name));
            order.into()
        })
    };
    let sorter = gtk::MultiSorter::new();
    sorter.append(ranking.clone());
    if let Some(columns) = column_view.sorter() {
        sorter.append(columns);
    }
    model.set_sorter(Some(&sorter));
    *inner.search_sorter.borrow_mut() = Some(ranking);
}

/// The menu that shows and hides columns.
fn columns_button(inner: &Rc<Inner>, columns: &[gtk::ColumnViewColumn]) -> gtk::MenuButton {
    let columns_button = gtk::MenuButton::new();
    columns_button.set_icon_name("view-list-symbolic");
    columns_button.set_tooltip_text(Some("Show additional package columns"));
    let columns_popover = gtk::Popover::new();
    let options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let toggleable = layout::specs().into_iter().filter(|spec| spec.toggleable);
    for (column, spec) in toggleable.filter_map(|spec| {
        let column = columns.iter().find(|c| c.id().as_deref() == Some(spec.key));
        column.map(|column| (column, spec))
    }) {
        column.set_visible(spec.visible);
        let toggle = gtk::CheckButton::with_label(column.title().as_deref().unwrap_or("Column"));
        column
            .bind_property("visible", &toggle, "active")
            .bidirectional()
            .sync_create()
            .build();
        // A column the user toggles while narrow keeps that choice when the
        // window widens instead of reverting to its saved wide visibility.
        let weak = Rc::downgrade(inner);
        let toggled_column = column.clone();
        toggle.connect_toggled(move |_| {
            if let Some(inner) = weak.upgrade() {
                if inner.narrow.get() {
                    inner
                        .wide_columns
                        .borrow_mut()
                        .retain(|(column, _)| column != &toggled_column);
                }
            }
        });
        options.append(&toggle);
    }
    columns_popover.set_child(Some(&options));
    columns_button.set_popover(Some(&columns_popover));
    columns_button
}

fn filter_bar(inner: &Rc<Inner>, columns_button: &gtk::MenuButton) -> gtk::Box {
    let filter_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    filter_bar.set_margin_start(10);
    filter_bar.set_margin_end(6);
    filter_bar.set_margin_top(4);
    filter_bar.set_margin_bottom(4);
    inner.filter_summary.set_hexpand(true);
    inner.filter_summary.set_xalign(0.0);
    inner.filter_summary.set_wrap(true);
    inner.filter_summary.add_css_class("dim-label");
    let reset = gtk::Button::with_label("Clear filters");
    {
        let weak = Rc::downgrade(inner);
        reset.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                for cb in inner.on_reset_filters.borrow().iter() {
                    cb();
                }
            }
        });
    }
    filter_bar.append(&inner.filter_summary);
    reset.add_css_class("flat");
    filter_bar.append(&reset);
    filter_bar.append(columns_button);
    filter_bar
}

fn column_view(inner: &Inner, selection: &gtk::MultiSelection) -> gtk::ColumnView {
    let column_view = gtk::ColumnView::new(Some(selection.clone()));
    *inner.column_view.borrow_mut() = Some(column_view.clone());
    column_view.set_show_row_separators(true);
    column_view.set_show_column_separators(true);
    column_view.add_css_class("package-catalog");
    column_view.set_vexpand(true);
    column_view
}
