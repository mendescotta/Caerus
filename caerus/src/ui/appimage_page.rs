//! AppImage management page: a sibling of the native/Flatpak pages, bound
//! to an `AppImageStore`. Entirely user-scope — no privileged session.
use crate::backend::appimage::{AppImageApp, AppImageAppObject, AppImageStore};
use crate::backend::appimage_update::{apply_update, check_update, UpdateCheck};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use crate::ui::dialog_util::{cancel_button_row, modal_window};
use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

fn app_of(obj: &glib::Object) -> AppImageApp {
    obj.clone()
        .downcast::<AppImageAppObject>()
        .map(|o| o.app())
        .unwrap_or_default()
}

fn update_source_label(update_source: &str) -> String {
    match parse_update_source(update_source) {
        UpdateSource::None => "None".to_string(),
        UpdateSource::Embedded(_) => "Embedded".to_string(),
        UpdateSource::GitHub { owner, repo, .. } => format!("GitHub: {owner}/{repo}"),
    }
}

fn run_async<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(T) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    let mut on_done = Some(on_done);
    glib::source::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match rx.try_recv() {
            Ok(result) => {
                if let Some(on_done) = on_done.take() {
                    on_done(result);
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        }
    });
}

fn confirm_remove(parent: Option<&gtk::Window>, name: &str, cb: impl Fn() + 'static) {
    let cb: Rc<dyn Fn()> = Rc::new(cb);
    let (dlg, outer) = modal_window("Remove AppImage?", parent, false, (420, -1), 10);

    let heading = gtk::Label::new(Some(
        "The AppImage file, its desktop entry, and its icon will be moved to the trash.",
    ));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let name_label = gtk::Label::new(Some(name));
    name_label.set_xalign(0.0);
    name_label.set_selectable(true);
    name_label.add_css_class("dim-label");
    outer.append(&name_label);

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let remove_btn = gtk::Button::with_label("Remove");
    remove_btn.add_css_class("destructive-action");
    btn_box.append(&remove_btn);
    outer.append(&btn_box);

    let dlg_for_cancel = dlg.clone();
    cancel_btn.connect_clicked(move |_| dlg_for_cancel.close());

    let dlg_for_remove = dlg.clone();
    remove_btn.connect_clicked(move |_| {
        cb();
        dlg_for_remove.close();
    });

    dlg.present();
}

struct Inner {
    widget: gtk::Box,
    #[allow(dead_code)]
    store: AppImageStore,
}

#[derive(Clone)]
pub struct AppImagePage {
    inner: Rc<Inner>,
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

impl AppImagePage {
    pub fn new(store: AppImageStore) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.set_margin_start(12);
        widget.set_margin_end(12);
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let add_button = gtk::Button::with_label("Add AppImage…");
        add_button.add_css_class("suggested-action");
        toolbar.append(&add_button);
        let error_label = gtk::Label::new(None);
        error_label.add_css_class("error");
        error_label.set_visible(false);
        error_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        toolbar.append(&error_label);
        widget.append(&toolbar);

        {
            let store = store.clone();
            let error_label = error_label.clone();
            add_button.connect_clicked(move |button| {
                let parent = button.root().and_downcast::<gtk::Window>();
                let dialog = gtk::FileDialog::new();
                dialog.set_title("Add AppImage");
                let filter = gtk::FileFilter::new();
                filter.add_pattern("*.AppImage");
                filter.set_name(Some("AppImage files"));
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));

                let store = store.clone();
                let error_label = error_label.clone();
                dialog.open(parent.as_ref(), gio::Cancellable::NONE, move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    match store.integrate_and_reload(&path) {
                        Ok(()) => error_label.set_visible(false),
                        Err(e) => {
                            error_label.set_text(&e);
                            error_label.set_visible(true);
                        }
                    }
                });
            });
        }

        let result_stack = gtk::Stack::new();
        result_stack.set_vexpand(true);

        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_vexpand(true);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        empty.append(&gtk::Label::new(Some("No AppImages integrated yet")));
        result_stack.add_named(&empty, Some("empty"));

        let selection = gtk::NoSelection::new(Some(store.list()));
        let column_view = gtk::ColumnView::new(Some(selection));
        column_view.append_column(&make_col("Name", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.name);
        }));
        column_view.append_column(&make_col("Version", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(
                item,
                if app.version.is_empty() {
                    "unknown"
                } else {
                    &app.version
                },
            );
        }));
        column_view.append_column(&make_col("Update Source", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &update_source_label(&app.update_source));
        }));
        {
            let store = store.clone();
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let check_btn = gtk::Button::with_label("Check for Updates");
                let apply_btn = gtk::Button::with_label("Apply Update");
                apply_btn.set_visible(false);
                let remove_btn = gtk::Button::with_label("Remove");
                remove_btn.add_css_class("destructive-action");
                let status = gtk::Label::new(None);
                status.set_xalign(0.0);
                status.set_ellipsize(gtk::pango::EllipsizeMode::End);
                row.append(&check_btn);
                row.append(&apply_btn);
                row.append(&remove_btn);
                row.append(&status);
                item.set_child(Some(&row));

                let li = item.clone();
                let row_for_check = row.clone();
                let apply_for_check = apply_btn.clone();
                let status_for_check = status.clone();
                check_btn.connect_clicked(move |button| {
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    button.set_sensitive(false);
                    let status_for_done = status_for_check.clone();
                    let apply_for_done = apply_for_check.clone();
                    let row_for_done = row_for_check.clone();
                    let button = button.clone();
                    let app_for_check = app.clone();
                    let desktop_path = app.desktop_path.clone();
                    let li_for_done = li.clone();
                    run_async(
                        move || check_update(&app_for_check),
                        move |result| {
                            button.set_sensitive(true);
                            // The row may have been recycled for a different
                            // item while this check was in flight (a reload
                            // triggered by another row's action, an add, a
                            // remove). Only act if it is still showing the
                            // app this check was started for.
                            let still_same = li_for_done
                                .item()
                                .is_some_and(|o| app_of(&o).desktop_path == desktop_path);
                            if !still_same {
                                return;
                            }
                            status_for_done.set_text(&match &result {
                                UpdateCheck::UpToDate => "Up to date".to_string(),
                                UpdateCheck::Available { tag, .. } => {
                                    format!("Update to {tag} available")
                                }
                                UpdateCheck::UnsupportedSource => {
                                    "Update manually — see upstream".to_string()
                                }
                                UpdateCheck::CheckFailed(message) => message.clone(),
                            });
                            let is_github = matches!(
                                parse_update_source(&app.update_source),
                                UpdateSource::GitHub { .. }
                            );
                            let show_apply =
                                is_github && matches!(result, UpdateCheck::Available { .. });
                            apply_for_done.set_visible(show_apply);
                            unsafe {
                                row_for_done.set_data("pending-check", (desktop_path, result));
                            }
                        },
                    );
                });

                let li = item.clone();
                let row_for_apply = row.clone();
                let store_for_apply = store.clone();
                let status_for_apply = status.clone();
                apply_btn.connect_clicked(move |button| {
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    if !matches!(
                        parse_update_source(&app.update_source),
                        UpdateSource::GitHub { .. }
                    ) {
                        return;
                    }
                    let pending = unsafe {
                        row_for_apply.data::<(std::path::PathBuf, UpdateCheck)>("pending-check")
                    };
                    let Some(pending) = pending else { return };
                    let (owner_desktop_path, check) = unsafe { pending.as_ref() }.clone();
                    // The pending result must belong to the app currently
                    // bound to this row — a row recycled for a different
                    // item in between Check and Apply must not apply a
                    // stale result onto the new app.
                    if owner_desktop_path != app.desktop_path {
                        return;
                    }
                    let UpdateCheck::Available { tag, download_url } = check else {
                        return;
                    };
                    button.set_sensitive(false);
                    let button = button.clone();
                    let status_for_done = status_for_apply.clone();
                    let store_for_done = store_for_apply.clone();
                    run_async(
                        move || apply_update(&app, &download_url, &tag),
                        move |result| {
                            button.set_sensitive(true);
                            match result {
                                Ok(_) => {
                                    status_for_done.set_text("Updated");
                                    button.set_visible(false);
                                    store_for_done.reload();
                                }
                                Err(message) => status_for_done.set_text(&message),
                            }
                        },
                    );
                });

                let li = item.clone();
                let store_for_remove = store.clone();
                let status_for_remove = status.clone();
                remove_btn.connect_clicked(move |button| {
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    let parent = button.root().and_downcast::<gtk::Window>();
                    let store = store_for_remove.clone();
                    let status = status_for_remove.clone();
                    let name = app.name.clone();
                    confirm_remove(parent.as_ref(), &name, move || {
                        if let Err(message) = store.remove_and_reload(&app) {
                            status.set_text(&message);
                        }
                    });
                });
            });
            factory.connect_bind(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(row) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                unsafe {
                    let _: Option<(std::path::PathBuf, UpdateCheck)> =
                        row.steal_data("pending-check");
                }
                if let Some(apply_btn) = row
                    .first_child()
                    .and_then(|w| w.next_sibling())
                    .and_then(|w| w.downcast::<gtk::Button>().ok())
                {
                    apply_btn.set_visible(false);
                }
                if let Some(status) = row.last_child().and_downcast::<gtk::Label>() {
                    status.set_text("");
                }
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

        Self {
            inner: Rc::new(Inner { widget, store }),
        }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }
}
