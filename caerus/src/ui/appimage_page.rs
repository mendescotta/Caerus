//! AppImage management page: a sibling of the native/Flatpak pages, bound
//! to an `AppImageStore`. Entirely user-scope — no privileged session.
use crate::backend::appimage::{AppImageApp, AppImageAppObject, AppImageStore};
use crate::backend::appimage_update::{apply_update, check_update, UpdateCheck};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use crate::ui::dialog_util::{cancel_button_row, modal_window};
use gio::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

/// Integrations (by desktop path, their stable ID) that an Apply or a
/// Remove is changing right now. Keyed by ID, not by row: rows are recycled
/// and rebound on every reload, but a removal and an update of the same
/// app must never overlap — a late Apply would recreate a just-removed app.
#[derive(Clone, Default)]
struct BusyIds(Rc<RefCell<HashSet<PathBuf>>>);

impl BusyIds {
    /// Claims `id`; `false` if another action already holds it.
    fn claim(&self, id: &std::path::Path) -> bool {
        self.0.borrow_mut().insert(id.to_path_buf())
    }

    fn is_busy(&self, id: &std::path::Path) -> bool {
        self.0.borrow().contains(id)
    }

    fn release(&self, id: &std::path::Path) {
        self.0.borrow_mut().remove(id);
    }
}

fn show_busy(error_label: &gtk::Label, name: &str) {
    error_label.set_text(&format!(
        "{name} is still being updated or removed; try again when that finishes"
    ));
    error_label.set_visible(true);
}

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

/// Runs `work` off the GTK main thread and delivers its result to `on_done`
/// on the main thread. `on_done` always runs exactly once: on a spawn
/// failure or if the worker thread panics (dropping `tx` without sending),
/// it gets `Err` instead of being skipped — every caller here disables a
/// button before calling this and only re-enables it in `on_done`, so a
/// silently-skipped completion would leave that button disabled forever.
fn run_async<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(Result<T, String>) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    // `Builder::spawn`, not `thread::spawn`: this runs on a GTK action
    // callback (Add/Check/Apply/Remove), where a panic from OS
    // thread-creation refusal would unwind across the C call boundary.
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(work());
        })
        .is_err()
    {
        on_done(Err("could not start a worker thread".to_string()));
        return;
    }
    let mut on_done = Some(on_done);
    glib::source::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match rx.try_recv() {
            Ok(result) => {
                if let Some(on_done) = on_done.take() {
                    on_done(Ok(result));
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if let Some(on_done) = on_done.take() {
                    on_done(Err("the worker thread stopped unexpectedly".to_string()));
                }
                glib::ControlFlow::Break
            }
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
                let button = button.clone();
                dialog.open(parent.as_ref(), gio::Cancellable::NONE, move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    // `integrate` runs the AppImage's own
                    // `--appimage-extract` (unpacking the whole squashfs)
                    // and may copy the file across filesystems — on the
                    // GTK main thread, a 100+ MB AppImage freezes the
                    // window for seconds. Only the plain-data result
                    // crosses back; `store.reload()` (GObject list splice)
                    // stays on the main thread, same as Check/Apply below.
                    button.set_sensitive(false);
                    let store_for_done = store.clone();
                    let error_label_for_done = error_label.clone();
                    let button_for_done = button.clone();
                    run_async(
                        move || crate::backend::appimage::integrate(&path),
                        move |result| {
                            button_for_done.set_sensitive(true);
                            match result.and_then(|r| r) {
                                Ok(_) => {
                                    error_label_for_done.set_visible(false);
                                    store_for_done.reload();
                                }
                                Err(e) => {
                                    error_label_for_done.set_text(&e);
                                    error_label_for_done.set_visible(true);
                                }
                            }
                        },
                    );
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
            let error_label = error_label.clone();
            let busy = BusyIds::default();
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

                // The row's handlers hold its list item and widgets weakly:
                // the item owns the row, which owns these buttons and so
                // their handlers, and a strong capture back up that chain
                // is a cycle that keeps every row (and the model behind
                // it) alive after the page is gone.
                let li = item.downgrade();
                let row_for_check = row.downgrade();
                let apply_for_check = apply_btn.downgrade();
                let status_for_check = status.downgrade();
                check_btn.connect_clicked(move |button| {
                    let Some(li) = li.upgrade() else { return };
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    button.set_sensitive(false);
                    let status_for_done = status_for_check.clone();
                    let apply_for_done = apply_for_check.clone();
                    let row_for_done = row_for_check.clone();
                    let button = button.downgrade();
                    let app_for_check = app.clone();
                    let desktop_path = app.desktop_path.clone();
                    let li_for_done = li.downgrade();
                    run_async(
                        move || check_update(&app_for_check),
                        move |result| {
                            // The page may have gone while the check ran.
                            let (
                                Some(button),
                                Some(li_for_done),
                                Some(status_for_done),
                                Some(apply_for_done),
                                Some(row_for_done),
                            ) = (
                                button.upgrade(),
                                li_for_done.upgrade(),
                                status_for_done.upgrade(),
                                apply_for_done.upgrade(),
                                row_for_done.upgrade(),
                            )
                            else {
                                return;
                            };
                            button.set_sensitive(true);
                            // A spawn failure or a worker panic is reported
                            // the same way a check that ran but failed is.
                            let result = result.unwrap_or_else(UpdateCheck::CheckFailed);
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
                                UpdateCheck::Available(release) if release.tag == app.version => {
                                    format!("A new {} build is available", release.tag)
                                }
                                UpdateCheck::Available(release) => {
                                    format!("Update to {} available", release.tag)
                                }
                                UpdateCheck::VersionUnknown(release) => {
                                    format!("Latest release is {}", release.tag)
                                }
                                UpdateCheck::UnsupportedSource => {
                                    "Update manually — see upstream".to_string()
                                }
                                UpdateCheck::NoSource => {
                                    "No update information — update manually".to_string()
                                }
                                UpdateCheck::CheckFailed(message) => message.clone(),
                            });
                            let is_github = matches!(
                                parse_update_source(&app.update_source),
                                UpdateSource::GitHub { .. }
                            );
                            let show_apply = is_github && result.release().is_some();
                            apply_for_done.set_visible(show_apply);
                            // SAFETY: every reader/writer of the
                            // "pending-check" key on this row uses the
                            // same type, `(PathBuf, UpdateCheck)` — here,
                            // `apply_btn`'s handler below, and
                            // `connect_bind`'s clear on rebind. No other
                            // key collides with this name on this widget.
                            unsafe {
                                row_for_done.set_data("pending-check", (desktop_path, result));
                            }
                        },
                    );
                });

                let li = item.downgrade();
                let row_for_apply = row.downgrade();
                let store_for_apply = store.clone();
                let error_label_for_apply = error_label.clone();
                let busy_for_apply = busy.clone();
                apply_btn.connect_clicked(move |button| {
                    let (Some(li), Some(row_for_apply)) = (li.upgrade(), row_for_apply.upgrade())
                    else {
                        return;
                    };
                    let Some(app) = li.item().map(|o| app_of(&o)) else {
                        return;
                    };
                    if !matches!(
                        parse_update_source(&app.update_source),
                        UpdateSource::GitHub { .. }
                    ) {
                        return;
                    }
                    // SAFETY: matches the type Check's handler above
                    // stores under this same key on this same row; see
                    // its comment.
                    let pending = unsafe {
                        row_for_apply.data::<(std::path::PathBuf, UpdateCheck)>("pending-check")
                    };
                    let Some(pending) = pending else { return };
                    // SAFETY: `data()` just returned this pointer as
                    // still valid for the row's `(PathBuf, UpdateCheck)`,
                    // and nothing else writes to this row between that
                    // call and this read.
                    let (owner_desktop_path, check) = unsafe { pending.as_ref() }.clone();
                    // The pending result must belong to the app currently
                    // bound to this row — a row recycled for a different
                    // item in between Check and Apply must not apply a
                    // stale result onto the new app.
                    if owner_desktop_path != app.desktop_path {
                        return;
                    }
                    let Some(release) = check.release().cloned() else {
                        return;
                    };
                    if !busy_for_apply.claim(&app.desktop_path) {
                        show_busy(&error_label_for_apply, &app.name);
                        return;
                    }
                    button.set_sensitive(false);
                    let button = button.clone();
                    let store_for_done = store_for_apply.clone();
                    let error_label_for_done = error_label_for_apply.clone();
                    let busy_for_done = busy_for_apply.clone();
                    let id = app.desktop_path.clone();
                    run_async(
                        move || apply_update(&app, &release),
                        move |result| {
                            busy_for_done.release(&id);
                            button.set_sensitive(true);
                            // `store_for_done.reload()` always rebinds
                            // every row — including this one, via
                            // `connect_bind` below, which clears its
                            // `status` label right back — and the row
                            // may since show another app, so no row-local
                            // place survives to report through. Report on
                            // the page-level `error_label` instead, which
                            // isn't rebound.
                            match result.and_then(|r| r) {
                                Ok(_) => error_label_for_done.set_visible(false),
                                Err(message) => {
                                    error_label_for_done.set_text(&message);
                                    error_label_for_done.set_visible(true);
                                }
                            }
                            store_for_done.reload();
                        },
                    );
                });

                let li = item.downgrade();
                let store_for_remove = store.clone();
                let error_label_for_remove = error_label.clone();
                let busy_for_remove = busy.clone();
                remove_btn.connect_clicked(move |button| {
                    let Some(app) = li.upgrade().and_then(|li| li.item()).map(|o| app_of(&o))
                    else {
                        return;
                    };
                    if busy_for_remove.is_busy(&app.desktop_path) {
                        show_busy(&error_label_for_remove, &app.name);
                        return;
                    }
                    let parent = button.root().and_downcast::<gtk::Window>();
                    let store = store_for_remove.clone();
                    let error_label = error_label_for_remove.clone();
                    let busy = busy_for_remove.clone();
                    let name = app.name.clone();
                    confirm_remove(parent.as_ref(), &name, move || {
                        // An Apply may have started while the dialog was
                        // open.
                        if !busy.claim(&app.desktop_path) {
                            show_busy(&error_label, &app.name);
                            return;
                        }
                        let store = store.clone();
                        let error_label = error_label.clone();
                        let busy = busy.clone();
                        let app = app.clone();
                        let id = app.desktop_path.clone();
                        // `remove` (trashing the desktop entry, icon and
                        // AppImage file) runs `gio trash` subprocesses —
                        // off the main thread for the same reason Add is.
                        run_async(
                            move || crate::backend::appimage::remove(&app),
                            move |result| {
                                busy.release(&id);
                                match result.and_then(|r| r) {
                                    Ok(()) => error_label.set_visible(false),
                                    Err(message) => {
                                        error_label.set_text(&message);
                                        error_label.set_visible(true);
                                    }
                                }
                                store.reload();
                            },
                        );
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
                // SAFETY: same type/key as Check's and Apply's handlers
                // above; this takes and drops any pending result so a
                // rebind for a different app can never see Check's result
                // for the previous one.
                unsafe {
                    let _: Option<(std::path::PathBuf, UpdateCheck)> =
                        row.steal_data("pending-check");
                }
                let check_btn = row.first_child();
                if let Some(apply_btn) = check_btn
                    .as_ref()
                    .and_then(WidgetExt::next_sibling)
                    .and_then(|w| w.downcast::<gtk::Button>().ok())
                {
                    apply_btn.set_visible(false);
                }
                // A launcher left behind by a partial removal (or an
                // AppImage deleted by hand) has nothing to check; Remove
                // finishes cleaning it up.
                let missing = item
                    .item()
                    .is_some_and(|o| !app_of(&o).appimage_path.exists());
                if let Some(check_btn) = check_btn {
                    check_btn.set_visible(!missing);
                }
                if let Some(status) = row.last_child().and_downcast::<gtk::Label>() {
                    status.set_text(if missing {
                        "AppImage file is missing — Remove cleans up its launcher"
                    } else {
                        ""
                    });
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
            // Weak: the list owns this handler, and result_stack owns the
            // ColumnView whose selection model owns the list — a strong
            // capture would keep the whole page alive after it's dropped.
            let result_stack = result_stack.downgrade();
            list.connect_items_changed(move |list, _, _, _| {
                let Some(result_stack) = result_stack.upgrade() else {
                    return;
                };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn dropping_the_page_releases_its_model_and_widgets() {
        crate::ui::run_on_gtk_thread(|| {
            let store = AppImageStore::new();
            let list = store.list();
            list.remove_all();
            // A bound row, so the row handlers' captures are exercised too.
            list.append(&AppImageAppObject::new(AppImageApp {
                name: "Fixture".into(),
                desktop_path: "/nonexistent/fixture.desktop".into(),
                appimage_path: "/nonexistent/Fixture.AppImage".into(),
                ..Default::default()
            }));
            let weak = list.downgrade();
            let page = AppImagePage::new(store);
            let window = gtk::Window::new();
            window.set_default_size(600, 300);
            window.set_child(Some(page.widget()));
            window.present();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !has_button(page.widget(), "Check for Updates")
                && std::time::Instant::now() < deadline
            {
                context.iteration(false);
            }
            assert!(
                has_button(page.widget(), "Check for Updates"),
                "the row was never set up, so its handlers weren't exercised"
            );
            window.destroy();
            drop(window);
            drop(page);
            drop(list);
            while context.iteration(false) {}
            assert!(
                weak.upgrade().is_none(),
                "the AppImage page keeps its model and widget tree alive after drop"
            );
        });
    }

    fn has_button(widget: &gtk::Widget, label: &str) -> bool {
        if widget
            .downcast_ref::<gtk::Button>()
            .is_some_and(|b| b.label().as_deref() == Some(label))
        {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            if has_button(&c, label) {
                return true;
            }
            child = c.next_sibling();
        }
        false
    }
}
