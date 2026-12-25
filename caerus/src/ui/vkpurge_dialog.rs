use crate::backend::session::Session;
use crate::ui::apply_dialog;
use crate::ui::dialog_util::{close_button, confirm, modal_window, present_focused, Confirm, Line};
use gio::prelude::*;
use glib::subclass::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::process::Command;
use std::rc::Rc;

mod imp {
    use super::*;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::KernelObject)]
    pub struct KernelObject {
        pub version: RefCell<String>,
        /// A property so that the row's check box can follow it.
        #[property(get, set)]
        pub checked: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KernelObject {
        const NAME: &'static str = "CaerusKernelObject";
        type Type = super::KernelObject;
    }

    #[glib::derived_properties]
    impl ObjectImpl for KernelObject {}
}

glib::wrapper! {
    pub struct KernelObject(ObjectSubclass<imp::KernelObject>);
}

impl KernelObject {
    fn new(version: String) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().version.replace(version);
        obj
    }
    fn version(&self) -> String {
        self.imp().version.borrow().clone()
    }
}

fn kernel_of(obj: &glib::Object) -> KernelObject {
    obj.clone()
        .downcast::<KernelObject>()
        .unwrap_or_else(|_| glib::Object::new::<KernelObject>())
}

fn parse_kernel_list(result: Result<std::process::Output, String>) -> Result<Vec<String>, String> {
    let output = result.map_err(|e| format!("failed to run vkpurge: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(if err.trim().is_empty() {
            "vkpurge list failed".to_string()
        } else {
            err.trim().to_string()
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

fn make_col(
    title: &str,
    width: i32,
    expand: bool,
    setup: impl Fn(&gtk::ListItem) + 'static,
    bind: impl Fn(&gtk::ListItem) + 'static,
) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();

    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            setup(item);
        }
    });

    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            bind(item);
        }
    });
    let col = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    if width > 0 {
        col.set_fixed_width(width);
    }
    col.set_expand(expand);
    col
}

fn refresh(list_store: &gio::ListStore, status_label: &gtk::Label) {
    list_store.remove_all();
    status_label.set_text("Listing removable kernels\u{2026}");
    status_label.set_visible(true);

    let mut cmd = Command::new("vkpurge");
    cmd.arg("list");
    let list_store = list_store.clone();
    let status_label = status_label.clone();
    crate::ui::dialog_util::run_command_async(cmd, move |result| {
        show_kernels(&list_store, &status_label, parse_kernel_list(result));
    });
}

fn show_kernels(
    list_store: &gio::ListStore,
    status_label: &gtk::Label,
    listed: Result<Vec<String>, String>,
) {
    // Two scans can be running at once, so each report replaces the list.
    list_store.remove_all();
    match listed {
        Ok(versions) if versions.is_empty() => {
            status_label.set_text("No removable kernel versions found.");
            status_label.set_visible(true);
        }
        Ok(versions) => {
            status_label.set_visible(false);
            for v in versions {
                list_store.append(&KernelObject::new(v));
            }
        }
        Err(e) => {
            status_label.set_text(&format!("Could not list kernels: {e}"));
            status_label.set_visible(true);
        }
    }
}

fn kernel_view(store: &gio::ListStore) -> gtk::ColumnView {
    let col_check = make_col(
        "",
        32,
        false,
        |item| {
            item.set_activatable(false);
            let cb = gtk::CheckButton::new();
            cb.set_halign(gtk::Align::Center);
            // Weak: the item owns the checkbox, which owns this handler.
            let li = item.downgrade();
            cb.connect_toggled(move |cb| {
                if let Some(obj) = li.upgrade().and_then(|li| li.item()).map(|o| kernel_of(&o)) {
                    obj.set_checked(cb.is_active());
                }
            });
            item.set_child(Some(&cb));
            // `item` as `this` is held weakly; `property_expression` would
            // hold it strongly from inside its own check box.
            gtk::PropertyExpression::new(
                gtk::ListItem::static_type(),
                gtk::Expression::NONE,
                "item",
            )
            .chain_property::<KernelObject>("checked")
            .bind(&cb, "active", Some(item));
        },
        |_| {},
    );
    let col_version = make_col(
        "Kernel Version",
        200,
        true,
        |item| {
            let l = gtk::Label::new(None);
            l.set_xalign(0.0);
            item.set_child(Some(&l));
        },
        |item| {
            let Some(obj) = item.item().map(|o| kernel_of(&o)) else {
                return;
            };

            let Some(l) = crate::ui::dialog_util::expect_item_child::<gtk::Label>(item) else {
                return;
            };
            l.set_text(&obj.version());
        },
    );

    let selection = gtk::NoSelection::new(Some(store.clone()));
    let column_view = gtk::ColumnView::new(Some(selection));
    column_view.append_column(&col_check);
    column_view.append_column(&col_version);
    column_view
}

fn check_all(store: &gio::ListStore) {
    let n = store.n_items();
    for i in 0..n {
        if let Some(obj) = store.item(i) {
            kernel_of(&obj).set_checked(true);
        }
    }
}

/// Keeps `button` sensitive only while some kernel in `store` is ticked.
fn follow_ticks(button: &gtk::Button, store: &gio::ListStore) {
    let button = button.downgrade();
    let update = Rc::new(move |store: &gio::ListStore| {
        if let Some(button) = button.upgrade() {
            button.set_sensitive(!checked_versions(store).is_empty());
        }
    });
    let watch = move |store: &gio::ListStore, position: u32, added: u32| {
        for obj in (position..position + added).filter_map(|i| store.item(i)) {
            let update = update.clone();
            // Weak: the store owns the object, which owns this handler.
            let store = store.downgrade();
            kernel_of(&obj).connect_checked_notify(move |_| {
                if let Some(store) = store.upgrade() {
                    update(&store);
                }
            });
        }
        update(store);
    };
    watch(store, 0, store.n_items());
    store.connect_items_changed(move |store, position, _, added| watch(store, position, added));
}

fn checked_versions(store: &gio::ListStore) -> Vec<String> {
    (0..store.n_items())
        .filter_map(|i| store.item(i))
        .map(|obj| kernel_of(&obj))
        .filter(KernelObject::checked)
        .map(|obj| obj.version())
        .collect()
}

pub fn show(parent: Option<&gtk::Window>, session: &Rc<dyn Session>) {
    let (dlg, outer) = modal_window("Purge Old Kernels", parent, true, (460, 420), 8);

    let hint = gtk::Label::new(Some(
        "Kernel versions no longer owned by any installed package and not \
         currently running — safe to remove. Select which ones to purge.",
    ));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    outer.append(&hint);

    let status_label = gtk::Label::new(None);
    status_label.set_xalign(0.0);
    status_label.set_margin_top(8);
    status_label.set_margin_bottom(8);
    status_label.set_visible(false);
    outer.append(&status_label);

    let list_store = gio::ListStore::new::<KernelObject>();

    let column_view = kernel_view(&list_store);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_child(Some(&column_view));
    scroll.set_vexpand(true);
    scroll.set_min_content_height(220);
    outer.append(&scroll);

    refresh(&list_store, &status_label);

    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk::Align::End);
    btn_box.set_margin_top(8);

    let reload_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload_btn.set_tooltip_text(Some("Re-scan for removable kernel versions"));
    let select_all_btn = gtk::Button::with_label("Select All");
    let purge_btn = gtk::Button::with_label("Purge Selected");
    purge_btn.add_css_class("destructive-action");
    follow_ticks(&purge_btn, &list_store);
    btn_box.append(&reload_btn);
    btn_box.append(&select_all_btn);
    btn_box.append(&purge_btn);
    outer.append(&btn_box);
    let close_btn = close_button(&outer, &dlg, 0);

    {
        let list_store = list_store.clone();
        let status_label = status_label.clone();
        reload_btn.connect_clicked(move |_| {
            refresh(&list_store, &status_label);
        });
    }

    {
        let list_store = list_store.clone();
        select_all_btn.connect_clicked(move |_| check_all(&list_store));
    }

    {
        let list_store = list_store;
        let session = session.clone();
        // Weak: a handler on a child that owns its window would keep it alive.
        let window = dlg.downgrade();
        let status_label = status_label;
        purge_btn.connect_clicked(move |_| {
            let versions = checked_versions(&list_store);
            if versions.is_empty() {
                return;
            }
            let list_store = list_store.clone();
            let status_label = status_label.clone();
            let session = session.clone();
            let parent = window.clone();
            confirm(
                window.upgrade().as_ref(),
                &Confirm {
                    title: "Purge Old Kernels?",
                    body: &[
                        Line::Text("These kernel versions and their modules will be removed:"),
                        Line::Detail(&versions.join("\n")),
                    ],
                    action: "Purge",
                    destructive: true,
                },
                move |yes| {
                    if !yes {
                        return;
                    }
                    // The versions the user was shown, even if the list has
                    // been scanned again since.
                    let cmd = format!("VKPURGE {}", versions.join(" "));
                    apply_dialog::run_recorded(
                        parent.upgrade().as_ref(),
                        &session,
                        &[cmd],
                        "Purging Old Kernels",
                        move |_success| {
                            refresh(&list_store, &status_label);
                        },
                    );
                },
            );
        });
    }

    present_focused(&dlg, &close_btn);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn store_of(versions: &[&str]) -> gio::ListStore {
        let store = gio::ListStore::new::<KernelObject>();
        for v in versions {
            store.append(&KernelObject::new(v.to_string()));
        }
        store
    }

    fn descendants<T: IsA<gtk::Widget>>(widget: &gtk::Widget, found: &mut Vec<T>) {
        if let Some(w) = widget.downcast_ref::<T>() {
            found.push(w.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            descendants(&widget, found);
            child = widget.next_sibling();
        }
    }

    /// The check boxes, once `view` shows every one of `versions`.
    fn boxes(view: &gtk::ColumnView, versions: &[&str]) -> Vec<gtk::CheckButton> {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            while context.iteration(false) {
                assert!(Instant::now() < deadline, "rows never settled");
            }
            let mut labels = Vec::<gtk::Label>::new();
            let mut found = Vec::new();
            descendants(view.upcast_ref(), &mut labels);
            descendants(view.upcast_ref(), &mut found);
            if found.len() == versions.len()
                && versions
                    .iter()
                    .all(|v| labels.iter().any(|l| l.text() == *v))
            {
                return found;
            }
            assert!(Instant::now() < deadline, "{} boxes", found.len());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn select_all_ticks_the_boxes_on_screen() {
        crate::ui::run_on_gtk_thread(|| {
            let old = ["6.1.1_1", "6.1.2_1", "6.1.3_1"];
            let store = store_of(&old);
            let view = kernel_view(&store);
            let window = gtk::Window::new();
            window.set_default_size(400, 400);
            window.set_child(Some(&view));
            window.present();
            boxes(&view, &old);

            let purge = gtk::Button::new();
            follow_ticks(&purge, &store);
            assert!(!purge.is_sensitive());

            check_all(&store);
            assert!(purge.is_sensitive());
            let ticked = boxes(&view, &old);
            assert!(ticked.iter().all(CheckButtonExt::is_active));
            assert_eq!(checked_versions(&store), old);

            ticked[0].set_active(false);
            let left = checked_versions(&store);
            assert_eq!(left.len(), 2);
            assert!(left.iter().all(|v| old.contains(&v.as_str())));

            let new = ["6.2.1_1", "6.2.2_1", "6.2.3_1"];
            store.remove_all();
            for v in new {
                store.append(&KernelObject::new(v.to_string()));
            }
            assert!(boxes(&view, &new).iter().all(|b| !b.is_active()));
            assert!(checked_versions(&store).is_empty());
            assert!(!purge.is_sensitive());

            // Kernels listed after the button started following them count too.
            boxes(&view, &new)[0].set_active(true);
            assert!(purge.is_sensitive());
            store.remove_all();
            assert!(!purge.is_sensitive());
            for v in new {
                store.append(&KernelObject::new(v.to_string()));
            }

            // Rows must not keep themselves alive once the window is gone.
            let weak = boxes(&view, &new)[0].downgrade();
            drop(ticked);
            window.destroy();
            drop(view);
            drop(window);
            assert!(weak.upgrade().is_none(), "check box kept alive");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_later_scan_replaces_the_list_instead_of_adding_to_it() {
        crate::ui::run_on_gtk_thread(|| {
            let store = store_of(&[]);
            let status = gtk::Label::new(None);
            let listed = || Ok(vec!["6.1.1_1".to_string(), "6.1.2_1".to_string()]);
            // Two scans can be running at once, and both report.
            show_kernels(&store, &status, listed());
            show_kernels(&store, &status, listed());
            assert_eq!(store.n_items(), 2);

            show_kernels(&store, &status, Err("boom".to_string()));
            assert_eq!(store.n_items(), 0);
            assert_eq!(status.text(), "Could not list kernels: boom");
        });
    }
}
