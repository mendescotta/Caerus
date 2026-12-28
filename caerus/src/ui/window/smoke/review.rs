// SPDX-License-Identifier: GPL-3.0-or-later

use crate::backend::package::{Package, PkgMark, PkgState};
use crate::backend::package_store::PackageStore;
use crate::ui::window::external_changes::check_external_db_change;
use crate::ui::window::geometry::WindowGeometry;
use crate::ui::window::review::show_pending_changes;
use crate::ui::window::smoke::drain_events;
use crate::ui::window::{build_window_state, WindowState};
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

pub(crate) fn smoke_test_partial_inventory() {
    let candidate = Package {
        name: "candidate".into(),
        state: PkgState::Installed,
        version_installed: Some("1_1".into()),
        version_available: Some("2_1".into()),
        candidate_stale: true,
        ..Package::default()
    };
    let recovered = Package {
        state: PkgState::Upgradable,
        candidate_stale: false,
        ..candidate.clone()
    };
    let store = PackageStore::partial_inventory_fixture(vec![candidate], vec![recovered]);
    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.PartialInventoryTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE).unwrap();
    let state = build_window_state(&app, WindowGeometry::default(), store.clone(), false);
    let load = || {
        state.header.btn_reload.emit_clicked();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while store.is_loading() && std::time::Instant::now() < deadline {
            drain_events();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!store.is_loading());
    };
    load();
    assert_eq!(
        store.candidate_warning().as_deref(),
        Some("Fixture repository unavailable.")
    );
    assert!(state.status_label.text().contains("inventory incomplete"));
    assert!(store.package("candidate").unwrap().candidate_stale);
    assert!(!state.header.btn_mark_upgrades.is_sensitive());
    assert!(state.header.btn_reload.is_sensitive());
    store.set_mark("candidate", PkgMark::Upgrade);
    assert_eq!(store.count_marked(), 0);
    store.set_mark("candidate", PkgMark::Remove);
    assert_eq!(store.count_marked(), 1);
    load();
    assert!(store.candidate_warning().is_none());
    assert!(!state.status_label.text().contains("inventory incomplete"));
    assert!(state.header.btn_mark_upgrades.is_sensitive());
    assert_eq!(store.count_marked(), 1);
    // The fixture has no third answer: a failed reload keeps the old list usable.
    load();
    assert!(!state.status_label.text().contains("Loading"));
    assert!(state.header.btn_apply.is_sensitive());
    assert!(state.header.btn_unmark_all.is_sensitive());
    assert!(state.header.btn_mark_upgrades.is_sensitive());
    state.window.close();
}

/// See `pending_review_lifecycle`; runs inside the single-thread GTK smoke test.
pub(crate) fn smoke_test_pending_review() {
    let package = Package {
        name: "candidate".into(),
        state: PkgState::Installed,
        version_installed: Some("1_1".into()),
        ..Package::default()
    };
    let store = PackageStore::repeating_fixture(vec![package]);
    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.PendingReviewTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE).unwrap();
    let state = build_window_state(&app, WindowGeometry::default(), store.clone(), false);
    store.load_async();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while store.is_loading() && std::time::Instant::now() < deadline {
        drain_events();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!store.is_loading());
    store.set_mark("candidate", PkgMark::Remove);
    pending_review_lifecycle(&state, &store);
    state.window.close();
}

/// Pending Changes must release its reload deferral however it goes away, a
/// change kept meanwhile must reload afterwards, and the dialog cannot open
/// over a load in flight.
fn pending_review_lifecycle(state: &Rc<WindowState>, store: &PackageStore) {
    let pump = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            drain_events();
            if !store.is_loading() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drain_events();
    };
    let loads = Rc::new(Cell::new(0u32));
    {
        let loads = loads.clone();
        store.connect_load_started(move || loads.set(loads.get() + 1));
    }
    let txn = crate::backend::db_watch::txn_activity();
    let old_change = || {
        let long_ago = crate::backend::db_watch::now_ms().saturating_sub(60_000);
        assert!(state.db_changes.on_event(long_ago, &txn));
    };
    let by_button = |name: &'static str| {
        let dialog = state
            .review_dialog
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        let mut stack = vec![dialog.upcast::<gtk::Widget>()];
        while let Some(widget) = stack.pop() {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                if button.label().as_deref() == Some(name) {
                    button.emit_clicked();
                    return;
                }
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                stack.push(c);
            }
        }
        panic!("no {name} button");
    };
    let dialog = || {
        state
            .review_dialog
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap()
    };
    for name in ["close", "destroy", "Keep editing"] {
        let before = loads.get();
        old_change();
        show_pending_changes(state);
        assert!(
            state.review_dialog.borrow().is_some(),
            "{name}: dialog opens"
        );
        // The kept change must not reload under the open dialog.
        check_external_db_change(state);
        pump();
        assert_eq!(loads.get(), before, "{name}: no reload while reviewing");
        match name {
            "close" => dialog().close(),
            "destroy" => dialog().destroy(),
            _ => by_button(name),
        }
        pump();
        assert!(
            state.review_dialog.borrow().is_none(),
            "{name}: deferral released"
        );
        assert_eq!(loads.get(), before + 1, "{name}: deferred reload runs");
    }
    // No dialog over a reload in flight.
    store.load_async();
    assert!(store.is_loading());
    show_pending_changes(state);
    assert!(state.review_dialog.borrow().is_none());
    pump();
}
