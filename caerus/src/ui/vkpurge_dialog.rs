// SPDX-License-Identifier: GPL-3.0-or-later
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
    use super::{Cell, RefCell};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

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

/// The kernels on screen, and the line that stands in for them.
struct KernelList {
    store: gio::ListStore,
    status: gtk::Label,
    /// The number of the newest scan started.
    scan: Cell<u32>,
}

impl KernelList {
    fn refresh(self: &Rc<Self>) {
        let scan = self.start_scan();
        let mut cmd = Command::new("vkpurge");
        cmd.arg("list");
        let list = self.clone();
        crate::ui::dialog_util::run_command_async(cmd, move |result| {
            list.show(scan, parse_kernel_list(result));
        });
    }

    /// Empties the list and returns the number to report the scan with.
    fn start_scan(&self) -> u32 {
        self.store.remove_all();
        self.status.set_text("Listing removable kernels\u{2026}");
        self.status.set_visible(true);
        self.scan.set(self.scan.get().wrapping_add(1));
        self.scan.get()
    }

    fn show(&self, scan: u32, listed: Result<Vec<String>, String>) {
        // Two scans can be running at once, and the older may end last.
        if scan != self.scan.get() {
            return;
        }
        match listed {
            Ok(versions) if versions.is_empty() => {
                self.status.set_text("No removable kernel versions found.");
            }
            Ok(versions) => {
                self.status.set_visible(false);
                for v in versions {
                    self.store.append(&KernelObject::new(v));
                }
            }
            Err(e) => self
                .status
                .set_text(&format!("Could not list kernels: {e}")),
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

/// Asks before purging the ticked kernels, and returns the question if there
/// was anything to ask. `finished` runs after the purge, however it went.
fn purge_checked(
    store: &gio::ListStore,
    session: &Rc<dyn Session>,
    parent: Option<&gtk::Window>,
    finished: impl Fn() + 'static,
) -> Option<gtk::Window> {
    let versions = checked_versions(store);
    if versions.is_empty() {
        return None;
    }
    let shown = versions.join("\n");
    let session = session.clone();
    let window = parent.map(ObjectExt::downgrade);
    Some(confirm(
        parent,
        &Confirm {
            title: "Purge Old Kernels?",
            body: &[
                Line::Text("These kernel versions and their modules will be removed:"),
                Line::Detail(&shown),
            ],
            action: "Purge",
            destructive: true,
        },
        move |yes| {
            if !yes {
                return;
            }
            // The versions the user was shown, even if the list has been
            // scanned again since.
            apply_dialog::run_recorded(
                window.and_then(|w| w.upgrade()).as_ref(),
                &session,
                &[format!("VKPURGE {}", versions.join(" "))],
                "Purging Old Kernels",
                move |_success| finished(),
            );
        },
    ))
}

pub(crate) fn show(parent: Option<&gtk::Window>, session: &Rc<dyn Session>) {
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

    let list = Rc::new(KernelList {
        store: gio::ListStore::new::<KernelObject>(),
        status: status_label,
        scan: Cell::new(0),
    });

    let column_view = kernel_view(&list.store);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_child(Some(&column_view));
    scroll.set_vexpand(true);
    scroll.set_min_content_height(220);
    outer.append(&scroll);

    list.refresh();

    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk::Align::End);
    btn_box.set_margin_top(8);

    let reload_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload_btn.set_tooltip_text(Some("Re-scan for removable kernel versions"));
    let select_all_btn = gtk::Button::with_label("Select All");
    let purge_btn = gtk::Button::with_label("Purge Selected");
    purge_btn.add_css_class("destructive-action");
    follow_ticks(&purge_btn, &list.store);
    btn_box.append(&reload_btn);
    btn_box.append(&select_all_btn);
    btn_box.append(&purge_btn);
    outer.append(&btn_box);
    let close_btn = close_button(&outer, &dlg, 0);

    {
        let list = list.clone();
        reload_btn.connect_clicked(move |_| list.refresh());
    }

    {
        let store = list.store.clone();
        select_all_btn.connect_clicked(move |_| check_all(&store));
    }

    {
        let session = session.clone();
        // Weak: a handler on a child that owns its window would keep it alive.
        let window = dlg.downgrade();
        purge_btn.connect_clicked(move |_| {
            let rescan = list.clone();
            purge_checked(
                &list.store,
                &session,
                window.upgrade().as_ref(),
                move || rescan.refresh(),
            );
        });
    }

    present_focused(&dlg, &close_btn);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::transaction::DisconnectReason;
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
    fn only_the_newest_scan_fills_the_list() {
        crate::ui::run_on_gtk_thread(|| {
            let list = KernelList {
                store: store_of(&[]),
                status: gtk::Label::new(None),
                scan: Cell::new(0),
            };
            let versions = || {
                (0..list.store.n_items())
                    .filter_map(|i| list.store.item(i))
                    .map(|o| kernel_of(&o).version())
                    .collect::<Vec<_>>()
            };
            let old = list.start_scan();
            let new = list.start_scan();
            // The older scan reports first: the newer one is still awaited.
            list.show(old, Ok(vec!["6.1.1_1".to_string()]));
            assert!(versions().is_empty());
            assert!(list.status.text().starts_with("Listing"));
            assert!(list.status.is_visible());
            list.show(new, Ok(vec!["6.1.2_1".to_string()]));
            assert_eq!(versions(), ["6.1.2_1"]);
            assert!(!list.status.is_visible());

            // The older scan reports last.
            let old = list.start_scan();
            let new = list.start_scan();
            list.show(new, Err("boom".to_string()));
            list.show(old, Ok(vec!["6.1.1_1".to_string()]));
            assert!(versions().is_empty());
            assert_eq!(list.status.text(), "Could not list kernels: boom");
            assert!(list.status.is_visible());
        });
    }

    /// Records what it is asked to run, and runs nothing. It never reports an
    /// end either, so nothing is written to the transaction history.
    #[derive(Default)]
    struct FakeSession {
        batches: RefCell<Vec<Vec<String>>>,
    }

    impl Session for FakeSession {
        fn connect_log(&self, _: Box<dyn Fn(&str)>) -> u64 {
            0
        }
        fn disconnect_log(&self, _: u64) {}
        fn connect_disconnected(&self, _: Box<dyn Fn(DisconnectReason)>) -> u64 {
            0
        }
        fn disconnect_disconnected(&self, _: u64) {}
        fn run_batch(&self, commands: Vec<String>, _: Box<dyn FnOnce(bool)>) {
            self.batches.borrow_mut().push(commands);
        }
    }

    fn click(window: &gtk::Window, label: &str) {
        let mut buttons = Vec::<gtk::Button>::new();
        descendants(window.upcast_ref(), &mut buttons);
        buttons
            .iter()
            .find(|b| b.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no {label} button"))
            .emit_clicked();
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn purging_runs_only_after_yes_and_only_what_was_shown() {
        crate::ui::run_on_gtk_thread(|| {
            let fake = Rc::new(FakeSession::default());
            let session: Rc<dyn Session> = fake.clone();
            let store = store_of(&["6.1.1_1", "6.1.2_1", "6.1.3_1"]);
            let ask = || purge_checked(&store, &session, None, || {});
            assert!(ask().is_none(), "nothing is ticked");

            for i in [0, 2] {
                kernel_of(&store.item(i).expect("kernel")).set_checked(true);
            }
            click(&ask().expect("question"), "Cancel");
            ask().expect("question").close();
            assert!(fake.batches.borrow().is_empty());

            let question = ask().expect("question");
            let mut labels = Vec::<gtk::Label>::new();
            descendants(question.upcast_ref(), &mut labels);
            assert!(labels.iter().any(|l| l.text() == "6.1.1_1\n6.1.3_1"));
            // A scan ends while the question is open, and other kernels get ticked.
            store.remove_all();
            store.append(&KernelObject::new("6.2.1_1".to_string()));
            check_all(&store);
            assert!(fake.batches.borrow().is_empty());
            click(&question, "Purge");
            assert_eq!(*fake.batches.borrow(), [["VKPURGE 6.1.1_1 6.1.3_1"]]);

            for window in gtk::Window::list_toplevels() {
                if let Ok(window) = window.downcast::<gtk::Window>() {
                    if window.title().as_deref() == Some("Purging Old Kernels") {
                        window.destroy();
                    }
                }
            }
        });
    }
}
