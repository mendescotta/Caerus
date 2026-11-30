//! Flatpak browsing page: a sibling of the native package list, bound to a
//! `FlatpakStore`. Install/update/remove actions land in a later task; this
//! page is read-only.
use crate::backend::flatpak::{FlatpakApp, FlatpakAppObject, FlatpakStore};
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

struct Inner {
    widget: gtk::Box,
    // Consumed by the row-action and remote-dialog tasks later in the plan.
    #[allow(dead_code)]
    store: FlatpakStore,
}

#[derive(Clone)]
pub struct FlatpakPage {
    inner: Rc<Inner>,
}

fn app_of(obj: &glib::Object) -> FlatpakApp {
    obj.clone()
        .downcast::<FlatpakAppObject>()
        .map(|o| o.app())
        .unwrap_or_default()
}

fn label_cell(item: &gtk::ListItem) {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    item.set_child(Some(&label));
}

fn make_col(title: &str, bind: impl Fn(&gtk::ListItem) + 'static) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            label_cell(item);
        }
    });
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            bind(item);
        }
    });
    let col = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    col.set_resizable(true);
    col
}

fn set_label_text(item: &gtk::ListItem, text: &str) {
    if let Some(label) = item.child().and_downcast::<gtk::Label>() {
        label.set_text(text);
    }
}

impl FlatpakPage {
    pub fn new(store: FlatpakStore) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.set_margin_start(12);
        widget.set_margin_end(12);
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search Flatpak apps"));
        widget.append(&search);

        let result_stack = gtk::Stack::new();
        result_stack.set_vexpand(true);

        let empty = gtk::Label::new(Some("No remotes configured yet"));
        empty.set_vexpand(true);
        result_stack.add_named(&empty, Some("empty"));

        let selection = gtk::NoSelection::new(Some(store.list()));
        let column_view = gtk::ColumnView::new(Some(selection));
        column_view.append_column(&make_col("Name", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.name);
        }));
        column_view.append_column(&make_col("Version", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.version);
        }));
        column_view.append_column(&make_col("Remote", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.remote);
        }));
        column_view.append_column(&make_col("Status", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(
                item,
                if app.installed {
                    "Installed"
                } else {
                    "Available"
                },
            );
        }));
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&column_view));
        result_stack.add_named(&scroller, Some("list"));
        result_stack.set_visible_child_name("empty");
        widget.append(&result_stack);

        Self {
            inner: Rc::new(Inner { widget, store }),
        }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }

    #[allow(dead_code)]
    pub fn store(&self) -> &FlatpakStore {
        &self.inner.store
    }
}
