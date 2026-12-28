// SPDX-License-Identifier: GPL-3.0-or-later

use crate::backend::package_store::PackageStore;
use crate::ui::window::build_window_state;
use crate::ui::window::geometry::WindowGeometry;
use crate::ui::window::smoke::{capture, settle};
use gtk::prelude::*;
use std::rc::Rc;

/// Opt in only on a machine with repository metadata: no sync or helper is used.
pub(super) fn cached_startup(app: &gtk::Application) {
    if std::env::var_os("CAERUS_TEST_LOCAL_STARTUP").is_none() {
        return;
    }
    let store = PackageStore::new();
    let completed = Rc::new(std::cell::Cell::new(None));
    let observed = completed.clone();
    store.connect_load_finished(move |count| observed.set(Some(count)));
    let state = build_window_state(
        app,
        WindowGeometry {
            width: 1440,
            height: 940,
            ..WindowGeometry::default()
        },
        store.clone(),
        true,
    );
    state.window.present();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while completed.get().is_none() && std::time::Instant::now() < deadline {
        settle();
    }
    let count = completed
        .get()
        .expect("cached repository data should load without a refresh");
    assert!(
        count > 0,
        "local repository metadata is required for this opt-in test"
    );
    assert_eq!(state.pkg_list.visible_counts().0, count);
    assert!(!state.sync_at_launch.get());
    state.pkg_list.assert_cached_rows_survive_refresh();
    capture(&state.window, "cached-startup");
    if state.pkg_list.select_package_by_name("firefox") {
        settle();
        capture(&state.window, "compact-inventory");
    }
    completed.set(None);
    store.load_async();
    assert_eq!(
        state.pkg_list.visible_counts().0,
        count,
        "reload must retain existing packages"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while completed.get().is_none() && std::time::Instant::now() < deadline {
        settle();
    }
    assert_eq!(
        completed.get(),
        Some(count),
        "a local reload should not be needed to discover more packages"
    );
    state.workflows.stack.set_visible_child_name("discover");
    settle();
    capture(&state.window, "discover-sections");
    state.workflows.discovery.show_for_test("Graphics", "");
    settle();
    capture(&state.window, "discover-category");
    if state.workflows.discovery.show_for_test("", "gimp") {
        settle();
        capture(&state.window, "discover-app");
    }
    state.window.destroy();
}
