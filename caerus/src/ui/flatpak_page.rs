//! Flatpak browsing page: a sibling of the native package list, bound to a
//! `FlatpakStore`.
use crate::backend::flatpak::{FlatpakApp, FlatpakAppObject, FlatpakStore};
use crate::backend::flatpak_session::{FlatpakScope, FlatpakSession};
use crate::backend::session::Session;
use crate::ui::apply_dialog;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

const FLATHUB_URL: &str = "https://flathub.org/repo/flathub.flatpakrepo";

fn run_action(button: &gtk::Button, store: &FlatpakStore, command: String, title: &str) {
    let parent = button.root().and_downcast::<gtk::Window>();
    let session: Rc<dyn Session> = Rc::new(FlatpakSession::new(FlatpakScope::User));
    let store = store.clone();
    apply_dialog::run_recorded(
        parent.as_ref(),
        &session,
        &[command],
        title,
        move |success| {
            if success {
                store.load_async();
            }
        },
    );
}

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

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search Flatpak apps"));
        search.set_hexpand(true);
        toolbar.append(&search);
        let manage_remotes = gtk::Button::with_label("Manage Remotes");
        toolbar.append(&manage_remotes);
        widget.append(&toolbar);

        let result_stack = gtk::Stack::new();
        result_stack.set_vexpand(true);

        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_vexpand(true);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        let empty_label = gtk::Label::new(Some("No Flatpak apps yet"));
        empty.append(&empty_label);
        let add_flathub_empty = gtk::Button::with_label("Add Flathub");
        add_flathub_empty.add_css_class("suggested-action");
        add_flathub_empty.set_halign(gtk::Align::Center);
        empty.append(&add_flathub_empty);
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
        {
            let store = store.clone();
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let primary = gtk::Button::new();
                let update = gtk::Button::with_label("Update");
                row.append(&primary);
                row.append(&update);
                item.set_child(Some(&row));

                let li = item.clone();
                let store_for_primary = store.clone();
                primary.connect_clicked(move |button| {
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    if app.installed {
                        run_action(
                            button,
                            &store_for_primary,
                            format!("FLATPAK_REMOVE {}", app.id),
                            "Removing Flatpak App",
                        );
                    } else {
                        run_action(
                            button,
                            &store_for_primary,
                            format!("FLATPAK_INSTALL {}", app.id),
                            "Installing Flatpak App",
                        );
                    }
                });

                let li = item.clone();
                let store_for_update = store.clone();
                update.connect_clicked(move |button| {
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    run_action(
                        button,
                        &store_for_update,
                        format!("FLATPAK_UPDATE {}", app.id),
                        "Updating Flatpak App",
                    );
                });
            });
            factory.connect_bind(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(app) = item.item().map(|o| app_of(&o)) else {
                    return;
                };
                let Some(row) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let Some(primary) = row.first_child().and_downcast::<gtk::Button>() else {
                    return;
                };
                let Some(update) = primary
                    .next_sibling()
                    .and_then(|w| w.downcast::<gtk::Button>().ok())
                else {
                    return;
                };
                primary.set_label(if app.installed { "Remove" } else { "Install" });
                update.set_visible(app.installed);
            });
            column_view.append_column(&gtk::ColumnViewColumn::new(Some("Actions"), Some(factory)));
        }
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&column_view));
        result_stack.add_named(&scroller, Some("list"));
        let list = store.list();
        result_stack.set_visible_child_name(if list.n_items() == 0 { "empty" } else { "list" });
        widget.append(&result_stack);

        {
            let result_stack = result_stack.clone();
            list.connect_items_changed(move |list, _, _, _| {
                result_stack.set_visible_child_name(if list.n_items() == 0 {
                    "empty"
                } else {
                    "list"
                });
            });
        }

        {
            let store = store.clone();
            add_flathub_empty.connect_clicked(move |button| {
                run_action(
                    button,
                    &store,
                    format!("FLATPAK_REMOTE_ADD flathub {FLATHUB_URL}"),
                    "Adding Flathub",
                );
            });
        }
        {
            let store = store.clone();
            manage_remotes.connect_clicked(move |button| {
                let parent = button.root().and_downcast::<gtk::Window>();
                let session: Rc<dyn Session> = Rc::new(FlatpakSession::new(FlatpakScope::User));
                let store = store.clone();
                crate::ui::flatpak_remotes::show(parent.as_ref(), session, move || {
                    store.load_async();
                });
            });
        }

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
